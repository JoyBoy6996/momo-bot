# Momo — Telegram group chatbot

Customized Rust fork of [Lyther/momo-bot](https://github.com/Lyther/momo-bot). Powered by Google Gemini by default; xAI Grok remains an optional provider. Politically neutral researcher and fact-checker with live web access; witty, chaotic, conversational personality that switches naturally between banter, savage comebacks, debate, research and serious answers; occasional profanity, adaptive response length and automatic language matching. Text only.

## Behaviour
- In groups, responds only to its exact Telegram @mention, a reply to its own message, or a command explicitly addressed to it (or sent in reply).
- Private text chats are supported. Commands: /start, /help, /reset. Other bots, media, and unsolicited messages are ignored for replies.
- Keeps the last 20 successful user/assistant exchanges and 20 recent ambient text messages per chat in RAM. /reset clears both for the current chat. The current addressed message and any direct quote take priority; older exchanges and ambient messages are optional context only when relevant. Roasting and callbacks to old jokes are not the default. No database, image processing, or random replies. Live web search uses optional Tavily for Gemini, or native xAI search for Grok.
- Recent group messages are sent as context to the selected AI provider when the bot is addressed. Tell group members about this and obtain appropriate consent before enabling full group visibility. If privacy mode stays enabled, context is limited to messages Telegram delivers.
- Recent conversation and duplicate tracking are temporary; optional long-term profiles persist through Telegram backups. Delivery is best-effort, not exactly-once. The original upstream modules are retained in the repository for reference but are not compiled by the new webhook runtime.

## Deploy on Render
1. Create a bot with [BotFather](https://t.me/BotFather) and obtain a token. For ambient group context, use /setprivacy -> Disable, then remove and re-add the bot if necessary. No admin permissions needed.
2. Create a [Gemini API key](https://aistudio.google.com/apikey) for an eligible free-tier project. Optionally create a [Tavily key](https://app.tavily.com/) for web search.
3. In [Render](https://dashboard.render.com/), choose New > Blueprint and connect this repository. The included render.yaml creates a free Docker web service.
4. Supply TELOXIDE_TOKEN and GEMINI_API_KEY in Render only. A webhook secret is generated automatically. After deployment, add TAVILY_API_KEY in Environment to enable internet search. For an existing service set AI_PROVIDER=gemini and GEMINI_MODEL=gemini-4-hydrogen manually. No automatic paid-provider fallback.
5. Deploy. The app registers its webhook automatically using RENDER_EXTERNAL_URL, exposes GET /health, and verifies Telegram's secret header on POST /webhook.
6. Add the bot to your group. Test an ordinary message, exact mention, reply, unrelated bot mention, and /help@your_bot_username.

Free Render services can sleep; the first response after inactivity may be delayed or lost, and recent chat history resets. No uptime guarantee. Do not run another polling or webhook process with the same Telegram token.

## Local development
Use Rust stable. Run cargo test; cargo build --release. To run the webhook locally, export the variables in env.example and set WEBHOOK_BASE_URL to an HTTPS endpoint that forwards to PORT. Never commit credentials. Docker builds run unit tests before compiling the release binary.

Personality: src/personality.rs. Runtime and tests: src/runtime.rs.

Upstream credits: Lyther and Momo Cat Bot Contributors.

## Research mode
Gemini defaults to gemini-4-hydrogen using the stateless Interactions API. Native Google Search grounding is not enabled (billing required for newer models). Optional TAVILY_API_KEY enables one basic search per addressed reply via model function calling. Normal banter needs no search. Without the key Momo must disclose that it cannot verify live claims. Search results are appended as source links; they are not automatically verified. Free quotas vary; Google may use free-tier prompts to improve products. Inform participants and avoid sensitive group data. To explicitly use Grok instead, set AI_PROVIDER=grok, GROK_API_KEY and optional GROK_MODEL in Render; xAI charges may apply. No automatic fallback to paid services.

## Persistent memory (optional)
Set MEMORY_CHANNEL_ID to a dedicated private Telegram channel's numeric ID in Render. Give the bot post, edit/pin and delete administrator permissions; leave the channel unpinned on first launch. Do not commit the channel ID. Momo restores the newest pinned momo_memory.json before serving messages, refuses corrupt or unrelated pinned files, and posts a new snapshot every six hours while running (catches up after waking). It pins the new file before removing the old. Telegram deletion may fail for old messages; the channel owner must remove any obsolete copies. Keep this channel dedicated to the bot and restrict access. Backups are readable JSON, not encrypted or end-to-end encrypted. Never store secrets, sensitive data or raw chat transcripts in them.

No new slash commands. In a group, mention or reply to Momo with:
- Group admin: `enable group memory` (announce and obtain group consent first), `group personality: gaming` (casual, chaotic, gaming, tech, research, mixed, serious), `group joke: insert non-personal catchphrase` (up to eight; `clear group jokes` removes them), or `disable group memory` to remove the group from the latest backup. Only add non-personal jokes with group consent; never include names, personal facts or other identifying information.
- Member: `remember me` to consent to profile storage; then `my language is Telugu`, `my humour is savage`, `my interests are gaming and technology`. Supported neutral interests are updated from explicit statements. The numeric ID is the stable key, so names can change. Only current member preferences are sent as persistent AI context.
- Member: `stop remembering me` withdraws consent and updates the backup. This is not a slash command. Older copies that Telegram refuses to delete must be removed by the channel owner.

/reset clears only the last 20 turns and ambient messages in the current chat. No raw chat or inferred personality profiles, political beliefs, sensitive traits or arbitrary private facts are persisted. Backup changes can be lost between successful snapshots. Consent changes and group settings trigger an immediate backup as well. No additional provider calls are needed for memory. If MEMORY_CHANNEL_ID is unset Momo runs without persistent storage. If configured but inaccessible or corrupt, startup fails rather than overwriting data. A single running instance is required.
