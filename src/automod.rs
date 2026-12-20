use std::{collections::HashMap, sync::Arc, time::Duration};

use regex::{Regex, RegexBuilder};
use serenity::all::{
    Action, Channel, ChannelId, Context, GuildId, Http, Message, PartialMember, Permissions,
    RoleId, Rule, Trigger, UserId,
};
use tokio::sync::RwLock;

/// A rule that matched, with details about what and which rule triggered.
pub struct AutomodMatch {
    pub matched: String,
    pub rule_name: String,
    pub action: ParsedAction
}

/// Auto moderation rule with pre-compiled regexes.
pub struct ParsedAutomodRule {
    pub name: String,
    pub exempt_roles: Vec<RoleId>,
    pub exempt_channels: Vec<ChannelId>,

    // Action
    pub action: ParsedAction,

    // Trigger
    pub allow_regex: Regex,
    pub deny_regex: Regex,
    pub regex_patterns: Vec<Regex>,
}

#[derive(Clone)]
pub struct ParsedAction {
    pub alert_msg: Option<String>,
    pub timeout_duration: Option<Duration>,
    pub alert_channel: Option<ChannelId>,
}

/// Cache of the auto moderation rules of all guilds, regularly refreshed from the Discord API.
#[derive(Default)]
pub struct RuleStore {
    exempt_roles: Vec<RoleId>,
    rules: RwLock<HashMap<GuildId, Vec<ParsedAutomodRule>>>,
}

impl RuleStore {
    pub fn new(exempt_roles: Vec<RoleId>) -> Self {
        Self {
            exempt_roles,
            ..Default::default()
        }
    }

    /// Fetches the auto moderation rules of the given guilds from Discord, replacing the cached
    /// rules with them.
    pub async fn refresh(&self, http: &Http, guilds: impl IntoIterator<Item = GuildId>) {
        let mut updated = HashMap::new();

        for guild_id in guilds {
            match guild_id.automod_rules(http).await {
                Ok(rules) => {
                    let parsed: Vec<_> = rules.into_iter().filter_map(parse_rule).collect();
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

    /// Checks the given content (e.g. the OCR text of an image) against the rules of the
    /// message's guild and returns the first match, if any.
    pub async fn check_message(
        &self,
        ctx: &Context,
        message: &Message,
        content: &str,
    ) -> Option<AutomodMatch> {
        let guild_id = message.guild_id?;

        let Some(member) = &message.member else {
            return None;
        };

        // ignore admins and members with a configured exempt role
        //
        // `member.permissions` is only populated in interactions, so for regular messages the
        // admin check falls back to the guild owner and the guild's roles with the administrator
        // permission from the cache
        let (owner_id, admin_roles) = match ctx.cache.guild(guild_id) {
            Some(guild) => (
                Some(guild.owner_id),
                guild
                    .roles
                    .values()
                    .filter(|role| role.permissions.administrator())
                    .map(|role| role.id)
                    .collect::<Vec<_>>(),
            ),
            None => (None, Vec::new()),
        };
        if is_exempt(
            message.author.id,
            member.permissions,
            &member.roles,
            owner_id,
            &admin_roles,
            &self.exempt_roles,
        ) {
            return None;
        }

        let parent_id = match message.channel(ctx).await {
            Ok(Channel::Guild(channel)) => channel.parent_id,
            _ => None,
        };

        let rules = self.rules.read().await;
        let Some(guild_rules) = rules.get(&guild_id) else {
            return None;
        };

        for rule in guild_rules {
            if !rule_applies(rule, member, message.channel_id, parent_id) {
                continue;
            }

            if let Some(matched) = rule.flag_if_blocking(content) {
                return Some(AutomodMatch {
                    matched,
                    rule_name: rule.name.clone(),
                    action: rule.action.clone()
                })
            }
        }

        None
    }
}

/// Parses a rule fetched from Discord, pre-compiling its regexes. Disabled rules and rules whose
/// trigger cannot be matched against text (e.g. Spam) are skipped.
fn parse_rule(rule: Rule) -> Option<ParsedAutomodRule> {
    if !rule.enabled {
        return None;
    }

    let Trigger::Keyword {
        strings,
        regex_patterns,
        allow_list,
    } = rule.trigger
    else {
        // only keyword rules can be matched against text
        return None;
    };

    Some(ParsedAutomodRule::from_parts(
        rule.name,
        rule.actions,
        rule.exempt_roles,
        rule.exempt_channels,
        strings,
        regex_patterns,
        allow_list,
    ))
}

impl ParsedAction {
    pub fn from_actions (actions: Vec<Action>) -> Self {
            let timeout_duration = actions
            .iter()
            .find_map(|a| {
                match a {
                    Action::Timeout(v) => Some(*v),
                    _ => None
                }
            });
        
        let alert_msg = actions
            .iter()
            .find_map(|a| {
                match a {
                    Action::BlockMessage{custom_message: Some(msg)} => Some(msg.clone()),
                    Action::BlockMessage{custom_message: None} => Some(String::new()),
                    _ => None
                }
            });

        let alert_channel = actions
            .iter()
            .find_map(|a| {
                match a {
                    Action::Alert(channel) => Some(*channel),
                    _ => None
                }
            });

        ParsedAction {
            timeout_duration,
            alert_msg,
            alert_channel
        }
    }
}

impl ParsedAutomodRule {
    /// Builds a rule with pre-compiled regexes from its raw trigger parts. Invalid regex patterns
    /// are skipped with a warning.
    pub fn from_parts(
        name: String,
        actions: Vec<Action>,
        exempt_roles: Vec<RoleId>,
        exempt_channels: Vec<ChannelId>,
        strings: Vec<String>,
        regex_patterns: Vec<String>,
        allow_list: Vec<String>,
    ) -> Self {
        let mut compiled = Vec::with_capacity(regex_patterns.len());
        for pattern in &regex_patterns {
            match Regex::new(pattern) {
                Ok(regex) => compiled.push(regex),
                Err(err) => log::warn!(
                    "Skipping invalid regex {:?} in automod rule {:?}: {}",
                    pattern,
                    name,
                    err
                ),
            }
        }

        let timeout_duration = actions
            .iter()
            .find_map(|a| {
                match a {
                    Action::Timeout(v) => Some(*v),
                    _ => None
                }
            });
        
        let alert_msg = actions
            .iter()
            .find_map(|a| {
                match a {
                    Action::BlockMessage{custom_message: Some(msg)} => Some(msg.clone()),
                    Action::BlockMessage{custom_message: None} => Some(String::new()),
                    _ => None
                }
            });

        let alert_channel = actions
            .iter()
            .find_map(|a| {
                match a {
                    Action::Alert(channel) => Some(*channel),
                    _ => None
                }
            });

        ParsedAutomodRule {
            name,
            action: ParsedAction::from_actions(actions),
            exempt_roles,
            exempt_channels,
            allow_regex: list_to_regex(&allow_list),
            deny_regex: list_to_regex(&strings),
            regex_patterns: compiled,
        }
    }
    // Returns a match only if the text triggers the rule *and* the rule would block the message.
    fn flag_if_blocking(&self, content: &str) -> Option<String> {
        if !self.blocks() {
            return None;
        }

        self.matches(content)
    }
    fn blocks(&self) -> bool {
        self.action.alert_msg.is_some()
    }

    fn matches(&self, content: &str) -> Option<String> {
        // Direct discord regex
        for regex in &self.regex_patterns {
            if let Some(found) = regex.find(content) {
                return Some(found.as_str().to_string());
            }
        }

        // Word regex filters
        for found in self.deny_regex.find_iter(content) {
            if !self.allow_regex.is_match(found.as_str()) {
                return Some(found.as_str().to_string());
            }
        }
        None
    }
}

fn action_kind(action: &Action) -> &'static str {
    match action {
        Action::BlockMessage { .. } => "BlockMessage",
        Action::Alert(_) => "Alert",
        Action::Timeout(_) => "Timeout",
        _ => "Unknown",
    }
}

fn list_to_regex(list: &[String]) -> Regex {
    let regex = list
        .iter()
        .map(|word| {
            let mut core = word.as_str();
            let leading_star = core
                .strip_prefix('*')
                .map(|rest| {
                    core = rest;
                })
                .is_some();
            let trailing_star = core
                .strip_suffix('*')
                .map(|rest| {
                    core = rest;
                })
                .is_some();

            let mut pattern = regex::escape(core).replace(' ', r"\s+");

            if leading_star {
                pattern.insert_str(0, r"\b\w*?");
            }
            if trailing_star {
                pattern.push_str(r"\w*?\b");
            }

            pattern
        })
        .collect::<Vec<_>>()
        .join("|");

    RegexBuilder::new(&regex)
        .case_insensitive(true)
        .build()
        .unwrap()
}

/// Whether a member is exempt from all automod checks: admins, the guild owner and members with
/// one of the configured exempt roles.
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

fn rule_applies(
    rule: &ParsedAutomodRule,
    member: &PartialMember,
    channel_id: ChannelId,
    parent_id: Option<ChannelId>,
) -> bool {
    for role in &rule.exempt_roles {
        if member.roles.contains(role) {
            return false;
        }
    }

    for exempt_channel_id in &rule.exempt_channels {
        if channel_id == *exempt_channel_id {
            return false;
        }

        // handle channel groups
        if parent_id == Some(*exempt_channel_id) {
            return false;
        }
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocrs::{ImageSource, OcrEngine, OcrEngineParams};
    use rten::Model;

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
            vec![Action::BlockMessage {
                custom_message: None,
            }],
            vec![],
            vec![],
            vec!["opsec".to_string(), "identity".to_string()],
            vec![],
            vec![],
        );

        assert_eq!(rule.name, "NSFW Words");
        assert!(rule.blocks());
        let matched = rule
            .flag_if_blocking(&text)
            .expect("expected the NSFW Words rule to flag the image text");
        //assert_eq!(matched.rule_name, "NSFW Words");
        assert!(
            matched.eq_ignore_ascii_case("opsec")
                || matched.eq_ignore_ascii_case("identity"),
            "unexpected matched word: {}",
            matched
        );
    }

    #[test]
    fn does_not_flag_rules_that_would_not_block() {
        // rule matches the text but only has an Alert action, so no message should be sent
        let rule = ParsedAutomodRule::from_parts(
            "NSFW Words".to_string(),
            vec![Action::Alert(ChannelId::new(123))],
            vec![],
            vec![],
            vec!["opsec".to_string(), "identity".to_string()],
            vec![],
            vec![],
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
