use std::{collections::HashSet, time::Duration};

use regex::{Regex, RegexBuilder};
use serenity::all::{
    Action, AutoModRule, ChannelId, Context, CreateEmbed, EditMember, GenericChannelId, Message, PartialMember, RoleId, Timestamp, Trigger,
};

/// Auto moderation rule with pre-compiled regexes.
pub struct ParsedAutomodRule {
    pub name: String,
    pub exempt_roles: HashSet<RoleId>,
    pub exempt_channels: HashSet<GenericChannelId>,

    // Action
    pub action: ParsedAction,

    // Trigger
    pub allow_regex: Option<Regex>,
    pub deny_regex: Regex,
    pub regex_patterns: Vec<Regex>,
}

#[derive(Clone, Debug)]
pub struct ParsedAction {
    pub alert_msg: Option<String>,
    pub timeout_duration: Option<Duration>,
    pub alert_channel: Option<GenericChannelId>,
}

impl ParsedAction {
    pub fn from_actions(actions: &[Action]) -> Self {
        let timeout_duration = actions.iter().find_map(|a| match a {
            Action::Timeout(v) => Some(*v),
            _ => None,
        });

        let alert_msg = actions.iter().find_map(|a| match a {
            Action::BlockMessage {
                custom_message: Some(msg),
            } => Some(msg.to_string()),
            Action::BlockMessage {
                custom_message: None,
            } => Some(String::new()),
            _ => None,
        });

        let alert_channel = actions.iter().find_map(|a| match a {
            Action::Alert(channel) => Some(*channel),
            _ => None,
        });

        ParsedAction {
            timeout_duration,
            alert_msg,
            alert_channel,
        }
    }

    pub async fn enforce(&self, message: &Message, text: String, matched: String, ctx: &Context) -> Option<CreateEmbed> {
        if let Some(timeout_duration) = self.timeout_duration {

            let until = Timestamp::from_unix_timestamp(message.id.created_at().unix_timestamp() + timeout_duration.as_secs() as i64).expect("Shouldn't fail in like 100 years at least");

            ctx.http.edit_member(
                message.guild_id.unwrap(),
                message.author.id,
                &EditMember::new()
                    .disable_communication_until(until)
                    .audit_log_reason("Automod matched image"),
                None,
            ).await;
        }

        // this means it should be deleted
        if self.alert_msg.is_some() {
            message.delete(&ctx.http, Some("Automod matched image")).await;
        }

        if let Some(channel) = self.alert_channel {
            
        }

        // TODO: send alert to user in DMs

        None
    }
}

impl ParsedAutomodRule {
    pub fn from_rule(rule: AutoModRule) -> Option<Self> {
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
            rule.name.to_string(),
            &rule.actions,
            &rule.exempt_roles,
            &rule.exempt_channels,
            &strings,
            &regex_patterns,
            &allow_list,
        ))
    }
    /// Builds a rule with pre-compiled regexes from its raw trigger parts. Invalid regex patterns
    /// are skipped with a warning.
    pub fn from_parts(
        name: String,
        actions: &[Action],
        exempt_roles: &[RoleId],
        exempt_channels: &[ChannelId],
        strings: &[String],
        regex_patterns: &[String],
        allow_list: &[String],
    ) -> Self {
        let mut compiled = Vec::with_capacity(regex_patterns.len());
        for pattern in regex_patterns {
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

        let exempt_channels = exempt_channels
            .iter()
            .map(|c| GenericChannelId::new(c.get()))
            .collect();

        ParsedAutomodRule {
            name,
            action: ParsedAction::from_actions(actions),
            exempt_roles: exempt_roles.iter().copied().collect(),
            exempt_channels,
            allow_regex: (!allow_list.is_empty()).then(|| list_to_regex(allow_list)),
            deny_regex: list_to_regex(strings),
            regex_patterns: compiled,
        }
    }
    // Returns a match only if the text triggers the rule *and* the rule would block the message.
    pub fn flag_if_blocking(&self, content: &str) -> Option<String> {
        if !self.blocks() {
            return None;
        }

        self.matches(content)
    }
    pub fn blocks(&self) -> bool {
        self.action.alert_msg.is_some()
    }

    pub fn applies(
        &self,
        member: &PartialMember,
        channel_id: GenericChannelId,
        parent_id: Option<GenericChannelId>,
    ) -> bool {
        for role in &member.roles {
            if self.exempt_roles.contains(role) {
                return false;
            }
        }

        if self.exempt_channels.contains(&channel_id) {
            return false;
        }

        if let Some(parent_id) = parent_id
            && self.exempt_channels.contains(&parent_id)
        {
            return false;
        }

        true
    }

    pub fn matches(&self, content: &str) -> Option<String> {
        // Direct discord regex
        for regex in &self.regex_patterns {
            if let Some(found) = regex.find(content) {
                return Some(found.as_str().to_string());
            }
        }

        // Word regex filters
        for found in self.deny_regex.find_iter(content) {
            // An empty allow list allows nothing
            let allowed = self
                .allow_regex
                .as_ref()
                .is_some_and(|regex| regex.is_match(found.as_str()));
            if !allowed {
                return Some(found.as_str().to_string());
            }
        }
        None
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

            if !leading_star {
                pattern.insert_str(0, r"\b");
            }
            if !trailing_star {
                pattern.push_str(r"\b");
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
