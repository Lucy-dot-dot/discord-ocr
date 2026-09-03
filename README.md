# discord-ocrs

![banner](assets/banner.png)

A Discord bot that runs OCR over images posted in guild channels and checks the extracted text against the guild's auto moderation keyword rules.

## Required bot permissions

| Permission | Reason |
|---|---|
| Message Content Intent *(privileged)* | Reading message content and attachments; must be enabled in the Developer Portal under *Bot → Privileged Gateway Intents* |
| View Channels | Seeing messages and fetching their attachments |
| Send Messages | Posting OCR output to `msg_channel` and automod alerts to `automod_channel` |
| Manage Server | Reading the guild's auto moderation rules |

The gateway intents `GUILD_MESSAGES` and `MESSAGE_CONTENT` are hardcoded in `src/main.rs`.

## Configuration (`config.toml`)

| Key | Type | Required | Default | Description |
|---|---|---|---|---|
| `token` | string | no | `DISCORD_TOKEN` env var | Bot token; falls back to the env var when empty or missing |
| `msg_channel` | channel ID | yes | – | Channel where the OCR text of every image is posted |
| `automod_channel` | channel ID | yes | – | Channel where alerts are posted when a blocking automod rule matches image text |
| `automod_exempt_roles` | list of role IDs | no | `[]` | Roles whose members bypass automod checks; the guild owner and administrators always bypass |

```toml
token = ""
msg_channel = 1234567890123456789
automod_channel = 1234567890123456789
automod_exempt_roles = [1234567890123456789]
```
