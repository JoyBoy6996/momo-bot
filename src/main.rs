mod runtime;
mod gemini;
mod cloudflare;
mod personality;
mod memory;
mod topic;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    pretty_env_logger::init();
    runtime::run().await
}

