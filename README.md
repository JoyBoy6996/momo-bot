# Momo — Telegram group chatbot

Customized Rust fork of [Lyther/momo-bot](https://github.com/Lyther/momo-bot). Powered by xAI Grok. Savage, human-like, chronically online personality; occasional profanity, adaptive response length, automatic language matching, serious answers when needed. Text only.

## Behaviour
- In groups, responds only to its exact Telegram @mention, a reply to its own message, or a command explicitly addressed to it (or sent in reply).
- Private text chats are supported. Commands: /start, /help, /reset. Other bots, media, and unsolicited messages are ignored for replies.
- Keeps the last 20 successful user/assistant exchanges and 20 recent ambient text messages per chat in RAM. /reset clears both for the current chat. No database, web search, image processing, or random replies.
- Recent group messages are sent as context to xAI when the bot is addressed. Tell group members about this and obtain appropriate consent before enabling full group visibility. If privacy mode stays enabled, context is limited to messages Telegram delivers.
- Memory and duplicate tracking are temporary; restarts, free-tier spin-down, and cache eviction lose them. Delivery is best-effort, not exactly-once. The original upstream modules are retained in the repository for reference but are not compiled by the new webhook runtime.

## Deploy on Render
1. Create a bot with [BotFather](https://t.me/BotFather) and obtain a token. For ambient group context, use /setprivacy -> Disable, then remove and re-add the bot if necessary. No admin permissions needed.
2. Create an API key at [xAI console](https://console.x.ai). API usage is billed separately.
3. In [Render](https://dashboard.render.com/), choose New > Blueprint and connect this repository. The included render.yaml creates a free Docker web service.
4. Supply TELOXIDE_TOKEN and GROK_API_KEY in Render only. A webhook secret is generated automatically. If the default GROK_MODEL is unavailable on your account, set it to an available xAI chat model.
5. Deploy. The app registers its webhook automatically using RENDER_EXTERNAL_URL, exposes GET /health, and verifies Telegram's secret header on POST /webhook.
6. Add the bot to your group. Test an ordinary message, exact mention, reply, unrelated bot mention, and /help@your_bot_username.

Free Render services can sleep; the first response after inactivity may be delayed or lost, and memory resets. No uptime guarantee. Do not run another polling or webhook process with the same Telegram token.

## Local development
Use Rust stable. Run cargo test; cargo build --release. To run the webhook locally, export the variables in env.example and set WEBHOOK_BASE_URL to an HTTPS endpoint that forwards to PORT. Never commit credentials. Docker builds run unit tests before compiling the release binary.

Personality: src/personality.rs. Runtime and tests: src/runtime.rs.

Upstream credits: Lyther and Momo Cat Bot Contributors.
