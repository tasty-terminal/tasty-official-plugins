use tasty_plugin_terminal_agent::Agent;

const PLUGIN_ID: &str = "com.tasty.omp";

fn main() -> anyhow::Result<()> {
    Agent::Omp.run(PLUGIN_ID, env!("CARGO_PKG_VERSION"), include_str!("omp.ts"))
}
