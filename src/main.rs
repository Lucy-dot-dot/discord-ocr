use image::ImageReader;
use log::LevelFilter;
use log4rs::append::console::ConsoleAppender;
use log4rs::append::rolling_file::RollingFileAppender;
use log4rs::append::rolling_file::policy::compound::CompoundPolicy;
use log4rs::append::rolling_file::policy::compound::roll::fixed_window::FixedWindowRoller;
use log4rs::append::rolling_file::policy::compound::trigger::size::SizeTrigger;
use log4rs::config::{Appender, Config as LogConfig, Logger, Root};
use log4rs::encode::pattern::PatternEncoder;
use ocrs::{ImageSource, OcrEngine, OcrEngineParams};
use rten::Model;
use serde::Deserialize;
use serenity::Client;
use serenity::all::{
    Attachment, Context, CreateMessage, Embed, EventHandler, FullEvent, GatewayIntents, GenericChannelId, Message, MessageReferenceKind, Token,
};
use serenity::prelude::Mentionable;
use std::error::Error;
use std::io::Cursor;
use std::sync::Arc;

use discord_ocrs::automod::RuleStore;

#[derive(Deserialize, Clone, Debug)]
pub struct Config {
    pub token: Token,
    #[serde(default)]
    pub msg_channel: GenericChannelId,
    pub automod_channel: GenericChannelId,
}

    fn format_embeds(embeds: &[Embed]) -> Vec<String> {
        // GIFs, only get the thumbnail url as it's static and can't be in any weird formats
        let urls = embeds
            .iter()
            .filter_map(|embed| embed.thumbnail.as_ref())
            .map(|thumbnail| thumbnail.url.to_string())
            .collect();

        return urls;
    }

    fn format_attachments(attachments: &[Attachment]) -> Vec<String> {
        let urls: Vec<String> = attachments
            .iter()
            .filter(|attachment| {
                attachment
                    .content_type
                    .as_deref()
                    .is_some_and(|content_type| content_type.starts_with("image/"))
            })
            .map(|attachment| {
                attachment.proxy_url.to_string()
            })
            .collect();

        return urls;
    }

    fn extract_images_urls(message: &Message)-> Vec<String> {
        let mut attachments = format_attachments(&message.attachments);
        attachments.extend(format_embeds(&message.embeds));

        // if message is a forward, handle it separately
        if let Some(reference) = &message.message_reference
            && reference.kind == MessageReferenceKind::Forward
        {

            for snapshot in &message.message_snapshots {
                attachments.extend(format_attachments(&snapshot.attachments));
                attachments.extend(format_embeds(&snapshot.embeds));
            }
        }
        attachments
    }

fn init_logging() -> Result<(), Box<dyn Error>> {
    let pattern = "{d(%Y-%m-%d %H:%M:%S)} {M} {l:5} - {m}{n}";

    let stdout = ConsoleAppender::builder()
        .encoder(Box::new(PatternEncoder::new(pattern)))
        .build();

    let roller = FixedWindowRoller::builder().build("logs/bot.{}.log", 5)?;
    let trigger = SizeTrigger::new(10 * 1024 * 1024);
    let policy = CompoundPolicy::new(Box::new(trigger), Box::new(roller));

    let file = RollingFileAppender::builder()
        .encoder(Box::new(PatternEncoder::new(pattern)))
        .build("logs/bot.log", Box::new(policy));

    let mut config_builder = LogConfig::builder()
        .appender(Appender::builder().build("stdout", Box::new(stdout)))
        .logger(Logger::builder().build("tracing", LevelFilter::Off))
        .logger(Logger::builder().build("rustls", LevelFilter::Info))
        .logger(Logger::builder().build("h2", LevelFilter::Info))
        .logger(Logger::builder().build("hyper_util", LevelFilter::Info))
        .logger(Logger::builder().build("serenity", LevelFilter::Info));

    let mut root_builder = Root::builder().appender("stdout");

    // In debug mode, only use stdout and show debug messages. In release mode
    // also attach the file appender, but fall back to stdout-only if the logs/
    // directory is not writable rather than crashing.
    let level = if cfg!(debug_assertions) {
        LevelFilter::Debug
    } else {
        match file {
            Ok(file) => {
                config_builder =
                    config_builder.appender(Appender::builder().build("file", Box::new(file)));
                root_builder = root_builder.appender("file");
                LevelFilter::Warn
            }
            Err(e) => {
                eprintln!(
                    "WARNING: file logger could not be initialised (logs/ not writable?), \
                     continuing with stdout only: {e}"
                );
                LevelFilter::Warn
            }
        }
    };

    let root = root_builder.build(level);
    let config = config_builder.build(root)?;

    log4rs::init_config(config)?;
    Ok(())
}

pub struct Handler {
    config: Arc<Config>,
    engine: OcrEngine,
    automod_rules: Arc<RuleStore>,
}

#[serenity::async_trait]
impl EventHandler for Handler {
    async fn dispatch(&self, ctx: &Context, event: &FullEvent) {
        match event {
            FullEvent::Message { new_message, .. } => {
                // Do not download if we don't need to check againt any rule
                if !self.automod_rules.should_check_message(ctx, new_message).await{
                    return;
                }

                let urls: Vec<String> = extract_images_urls(&new_message);

                let mut images = vec![];
                for url in urls {
                    log::debug!("Fetching image: {}", url);
                    match reqwest::get(&url).await {
                        Ok(content) => {
                            if content.status().is_success() {
                                log::debug!("Fetching bytes: {}", url);
                                let bytes = match content.bytes().await {
                                    Ok(bytes) => bytes,
                                    Err(err) => {
                                        log::error!("Error fetching image: {}", err);
                                        continue;
                                    }
                                };
                                log::debug!("Fetched image: {}bytes", bytes.len());
                                images.push(bytes);
                            } else {
                                log::error!(
                                    "Error fetching image: {} {}",
                                    content.status(),
                                    content.text().await.unwrap_or_default()
                                );
                            }
                        }
                        Err(err) => {
                            log::error!("Error fetching image: {}", err);
                        }
                    }
                }

                for img in images {
                    log::debug!("Parsing image");
                    // TODO: animated images (GIFs) only decode their first frame
                    let parsed = match ImageReader::new(Cursor::new(img)).with_guessed_format() {
                        Ok(image) => match image.decode() {
                            Ok(image) => image.into_rgb8(),
                            Err(err) => {
                                log::error!("Error decoding image: {}", err);
                                continue;
                            }
                        },
                        Err(err) => {
                            log::error!("Error guessing image format: {}", err);
                            continue;
                        }
                    };

                    let img_source =
                        match ImageSource::from_bytes(parsed.as_raw(), parsed.dimensions()) {
                            Ok(img_source) => img_source,
                            Err(err) => {
                                log::error!("Error creating image source: {}", err);
                                continue;
                            }
                        };
                    log::debug!("Parsed image");
                    let prepared = match self.engine.prepare_input(img_source) {
                        Ok(output) => output,
                        Err(err) => {
                            log::error!("Error preparing input: {}", err);
                            continue;
                        }
                    };
                    log::debug!("Prepared image for OCR");
                    let text = match self.engine.get_text(&prepared) {
                        Ok(text) => text,
                        Err(err) => {
                            log::error!("Error getting text: {}", err);
                            continue;
                        }
                    };
                    log::debug!("Detected text: {}", text);

                    match self
                        .config
                        .msg_channel
                        .send_message(&ctx.http, CreateMessage::new().content(&text))
                        .await
                    {
                        Ok(_) => {
                            log::debug!("Message sent successfully");
                        }
                        Err(err) => {
                            log::error!("Error sending message: {}", err);
                        }
                    }

                    if let Some(matched) = self
                        .automod_rules
                        .check_message(&ctx, &new_message, &text)
                        .await
                    {
                        log::info!(
                            "Automod rule {:?} matched image text from {}",
                            matched.rule_name,
                            new_message.author.tag()
                        );
                        let alert = format!(
                            "Automod rule **{}** matched text in an image by {} ({}) in {}: `{}`\n{}",
                            matched.rule_name,
                            new_message.author.mention(),
                            new_message.author.tag(),
                            new_message.channel_id.mention(),
                            matched.matched,
                            new_message.link()
                        );
                        if let Err(err) = self
                            .config
                            .automod_channel
                            .send_message(&ctx.http, CreateMessage::new().content(alert))
                            .await
                        {
                            log::error!("Error sending automod alert: {}", err);
                        }
                    }
                }
            }
            FullEvent::GuildCreate { guild, .. } => {
                self.automod_rules
                    .refresh_guild(&ctx.http, guild.id())
                    .await;
            }

            FullEvent::GuildDelete { incomplete, .. } => {
                self.automod_rules.remove_guild(incomplete.id).await;
            }

            FullEvent::AutoModRuleCreate { rule, .. }
            | FullEvent::AutoModRuleDelete { rule, .. }
            | FullEvent::AutoModRuleUpdate { rule, .. } => {
                self.automod_rules
                    .refresh_guild(&ctx.http, rule.guild_id)
                    .await;
            }

            FullEvent::Ready {
                data_about_bot: _, ..
            } => {
                log::info!("Bot is online and watching for invites coming in");
            }
            _ => (),
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    init_logging()?;

    let det_model_bytes = include_bytes!("../text-detection.rten");
    let rec_model_bytes = include_bytes!("../text-recognition.rten");
    let detection_model = Model::load(det_model_bytes.to_vec())?;
    let recognition_model = Model::load(rec_model_bytes.to_vec())?;
    let params = OcrEngineParams {
        detection_model: Some(detection_model),
        recognition_model: Some(recognition_model),
        ..Default::default()
    };
    let engine = OcrEngine::new(params)?;

    let raw = std::fs::read_to_string("config.toml")?;
    let config: Config = toml::from_str(&raw)?;

    let handler = Handler {
        config: Arc::new(config),
        engine,
        automod_rules: Arc::new(RuleStore::new()),
    };

    let intents = GatewayIntents::MESSAGE_CONTENT | GatewayIntents::GUILD_MESSAGES;

    let mut client = Client::builder(handler.config.token.clone(), intents)
        .event_handler(Arc::new(handler))
        .await?;
    client.start().await?;
    Ok(())
}
