mod runtime;
mod gemini;
mod personality;
mod memory;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    pretty_env_logger::init();
    runtime::run().await
}
