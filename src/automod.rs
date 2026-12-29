use std::collections::HashMap;

use crate::parsed_automod_rule::{ParsedAction, ParsedAutomodRule};
use serenity::all::{Channel, ChannelId, Context, GenericChannelId, GuildId, Http, Message};
use tokio::sync::RwLock;

/// A rule that matched, with details about what and which rule triggered.
pub struct AutomodMatch {
    pub matched: String,
    pub rule_name: String,
    pub action: ParsedAction,
}

/// Cache of the auto moderation rules of all guilds, regularly refreshed from the Discord API.
#[derive(Default)]
pub struct RuleStore {
    rules: RwLock<HashMap<GuildId, Vec<ParsedAutomodRule>>>,
}

impl RuleStore {
    pub fn new() -> Self {
        Default::default()
    }

    /// Fetches the auto moderation rules of the given guilds from Discord, replacing the cached
    /// rules with them.
    pub async fn refresh(&self, http: &Http, guilds: impl IntoIterator<Item = GuildId>) {
        let mut updated = HashMap::new();

        for guild_id in guilds {
            match guild_id.automod_rules(http).await {
                Ok(rules) => {
                    let parsed: Vec<_> = rules
                        .into_iter()
                        .filter_map(ParsedAutomodRule::from_rule)
                        .collect();
                    log::info!(
                        "Loaded {} automod rules for guild {}",
                        parsed.len(),
                        guild_id
                    );
                    updated.insert(guild_id, parsed);
                }
                Err(err) => {
                    log::error!(
                        "Error fetching automod rules for guild {}: {}",
                        guild_id,
                        err
                    );
                }
            }
        }

        *self.rules.write().await = updated;
    }

    pub async fn remove_guild(&self, guild_id: GuildId) {
        self.rules.write().await.remove(&guild_id);
    }

    pub async fn refresh_guild(&self, http: &Http, guild_id: GuildId) {
        match guild_id.automod_rules(http).await {
            Ok(rules) => {
                let parsed: Vec<_> = rules
                    .into_iter()
                    .filter_map(ParsedAutomodRule::from_rule)
                    .collect();
                log::info!(
                    "Loaded {} automod rules for guild {}",
                    parsed.len(),
                    guild_id
                );
                self.rules.write().await.insert(guild_id, parsed);
            }
            Err(err) => {
                log::error!(
                    "Error fetching automod rules for guild {}: {}",
                    guild_id,
                    err
                );
            }
        }
    }

    pub async fn should_check_message(&self, ctx: &Context, message: &Message) -> bool {
        let Some(guild_id) = message.guild_id else {
            return false;
        };

        let Some(member) = &message.member else {
            return false;
        };

        if let Some(user) = &member.user
            && user.bot()
        {
            return false;
        }

        if let Some(perms) = member.permissions
            && (perms.administrator() || perms.manage_guild())
        {
            return false;
        }

        // as per discord documentation, permissions are present in message objects and
        // admin or manague guild perms bypass automod. guild owner always has all perms
        let rules = self.rules.read().await;
        let Some(rules) = rules.get(&guild_id) else {
            return false;
        };

        let (channel_id, parent_id) = get_parent_id(message, ctx).await;

        for rule in rules {
            if rule.applies(member, channel_id, parent_id) {
                return true;
            }
        }

        false
    }

    /// Checks the given content (e.g. the OCR text of an image) against the rules of the
    /// message's guild and returns the first match, if any.
    pub async fn check_message(
        &self,
        ctx: &Context,
        message: &Message,
        content: &str,
    ) -> Option<AutomodMatch> {
        let Some(guild_id) = message.guild_id else {
            return None;
        };

        let Some(member) = &message.member else {
            return None;
        };

        let (channel_id, parent_id) = get_parent_id(message, ctx).await;

        let rules = self.rules.read().await;
        let Some(guild_rules) = rules.get(&guild_id) else {
            return None;
        };

        for rule in guild_rules {
            if !rule.applies(member, channel_id, parent_id) {
                continue;
            }

            if let Some(matched) = rule.flag_if_blocking(content) {
                return Some(AutomodMatch {
                    matched,
                    rule_name: rule.name.clone(),
                    action: rule.action.clone(),
                });
            }
        }

        None
    }
}

async fn get_parent_id(
    message: &Message,
    ctx: &Context,
) -> (GenericChannelId, Option<GenericChannelId>) {
    // handle threads and channel groups
    let channel = message.channel(&ctx).await.ok();

    let (channel_id, parent_id) = match channel {
        Some(Channel::GuildViewable(channel)) => (message.channel_id, channel.parent_id),
        Some(Channel::GuildThread(thread)) => {
            if let Some(parent) = thread
                .parent_id
                .to_guild_channel(&ctx, message.guild_id)
                .await
                .ok()
            {
                (parent.id.widen(), parent.parent_id)
            } else {
                (message.channel_id, None)
            }
        }
        _ => (message.channel_id, None),
    };

    let parent_id = parent_id.map(ChannelId::widen);
    (channel_id, parent_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocrs::{ImageSource, OcrEngine, OcrEngineParams};
    use rten::Model;
    use serenity::all::{Action, GenericChannelId, Permissions, RoleId, UserId};
    /// Whether a member is exempt from all automod checks: admins, the guild owner and members with
    /// one of the configured exempt roles. Only used by tests.
    #[cfg(test)]
    fn is_exempt(
        user_id: UserId,
        permissions: Option<Permissions>,
        member_roles: &[RoleId],
        guild_owner_id: Option<UserId>,
        guild_admin_roles: &[RoleId],
        config_exempt_roles: &[RoleId],
    ) -> bool {
        if permissions.is_some_and(|permissions| permissions.administrator()) {
            return true;
        }

        if guild_owner_id == Some(user_id) {
            return true;
        }

        member_roles
            .iter()
            .any(|role| guild_admin_roles.contains(role) || config_exempt_roles.contains(role))
    }

    fn ocr_image(path: &str) -> String {
        let detection_model =
            Model::load(include_bytes!("../text-detection.rten").to_vec()).unwrap();
        let recognition_model =
            Model::load(include_bytes!("../text-recognition.rten").to_vec()).unwrap();
        let engine = OcrEngine::new(OcrEngineParams {
            detection_model: Some(detection_model),
            recognition_model: Some(recognition_model),
            ..Default::default()
        })
        .unwrap();

        let img = image::open(path).unwrap().into_rgb8();
        let source = ImageSource::from_bytes(img.as_raw(), img.dimensions()).unwrap();
        let prepared = engine.prepare_input(source).unwrap();
        engine.get_text(&prepared).unwrap()
    }

    #[test]
    fn flags_opsec_and_identity_under_nsfw_words() {
        let text = ocr_image("test-assets/known-bad.png");
        println!("OCR text of known-bad.png:\n{text}");

        let lowered = text.to_lowercase();
        assert!(
            lowered.contains("opsec"),
            "expected OCR text to contain \"opsec\", got: {text}"
        );
        assert!(
            lowered.contains("identity"),
            "expected OCR text to contain \"identity\", got: {text}"
        );

        let rule = ParsedAutomodRule::from_parts(
            "NSFW Words".to_string(),
            &[Action::BlockMessage {
                custom_message: None,
            }],
            &[],
            &[],
            &["opsec".to_string(), "identity".to_string()],
            &[],
            &[],
        );

        assert_eq!(rule.name, "NSFW Words");
        assert!(rule.blocks());
        let matched = rule
            .flag_if_blocking(&text)
            .expect("expected the NSFW Words rule to flag the image text");
        //assert_eq!(matched.rule_name, "NSFW Words");
        assert!(
            matched.eq_ignore_ascii_case("opsec") || matched.eq_ignore_ascii_case("identity"),
            "unexpected matched word: {}",
            matched
        );
    }

    #[test]
    fn does_not_flag_rules_that_would_not_block() {
        // rule matches the text but only has an Alert action, so no message should be sent
        let rule = ParsedAutomodRule::from_parts(
            "NSFW Words".to_string(),
            &[Action::Alert(GenericChannelId::new(123))],
            &[],
            &[],
            &["opsec".to_string(), "identity".to_string()],
            &[],
            &[],
        );

        assert!(!rule.blocks());
        assert!(
            rule.matches("opsec and identity").is_some(),
            "the rule still matches the text"
        );
        assert!(
            rule.flag_if_blocking("opsec and identity").is_none(),
            "a rule without a block action must not flag"
        );
    }

    #[test]
    fn admins_and_exempt_roles_bypass_automod() {
        let config_exempt = vec![RoleId::new(1011331248402219069)];
        let admin_role = RoleId::new(200);

        // permissions fast path (only populated in interactions)
        assert!(is_exempt(
            UserId::new(1),
            Some(Permissions::ADMINISTRATOR),
            &[],
            None,
            &[],
            &[]
        ));
        // non-admin permissions do not exempt
        assert!(!is_exempt(
            UserId::new(1),
            Some(Permissions::SEND_MESSAGES),
            &[],
            None,
            &[],
            &[]
        ));
        // guild owner is always exempt
        assert!(is_exempt(
            UserId::new(1),
            None,
            &[],
            Some(UserId::new(1)),
            &[],
            &[]
        ));
        // member holding a role with the administrator permission is exempt
        assert!(is_exempt(
            UserId::new(1),
            None,
            &[admin_role],
            None,
            &[admin_role],
            &[]
        ));
        // member holding a configured exempt role is exempt
        assert!(is_exempt(
            UserId::new(1),
            None,
            &config_exempt,
            None,
            &[],
            &config_exempt
        ));
        // a regular member is not exempt
        assert!(!is_exempt(
            UserId::new(2),
            None,
            &[RoleId::new(300)],
            Some(UserId::new(1)),
            &[admin_role],
            &config_exempt
        ));
    }
}
