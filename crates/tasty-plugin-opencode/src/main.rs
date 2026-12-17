use tasty_plugin_terminal_agent::Agent;

const PLUGIN_ID: &str = "com.tasty.opencode";

fn main() -> anyhow::Result<()> {
    Agent::OpenCode.run(
        PLUGIN_ID,
        env!("CARGO_PKG_VERSION"),
        include_str!("opencode.mjs"),
    )
}
