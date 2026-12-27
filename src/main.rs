mod runtime;
mod gemini;
mod cloudflare;
mod personality;
mod memory;
mod member_patterns;
mod topic;
mod reply_style;
mod group_role;
mod owner_defense;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    pretty_env_logger::init();
    runtime::run().await
}

