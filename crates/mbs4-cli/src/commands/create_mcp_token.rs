use std::time::Duration;

use anyhow::Context as _;
use clap::Parser;
use mbs4_auth::mcp::{McpTokenManager, MCP_SECRET_FILE};
use mbs4_types::config::BackendConfig;

use crate::commands::Executor;

/// Create a token for AI agents, valid only for the MCP endpoint
#[derive(Parser, Debug)]
pub struct CreateMcpTokenCmd {
    #[command(flatten)]
    backend: BackendConfig,
    #[arg(
        short,
        long,
        help = "Name of the token, identifies it in the server log"
    )]
    name: String,
    #[arg(
        long,
        default_value = "1 year",
        help = "Token validity in human friendly format (e.g. 1year, 30d, 12h)",
        value_parser = humantime::parse_duration
    )]
    validity: Duration,
}

impl CreateMcpTokenCmd {
    fn create_token(self) -> anyhow::Result<String> {
        let data_dir = self.backend.data_dir();
        let secret_file = data_dir.join(MCP_SECRET_FILE);
        if !secret_file.try_exists()? {
            eprintln!(
                "Creating new MCP secret {}, restart the server if it is running",
                secret_file.display()
            );
        }
        let tokens = McpTokenManager::from_data_dir(&data_dir)
            .with_context(|| format!("Cannot use MCP secret {}", secret_file.display()))?;
        Ok(tokens.issue(self.name, self.validity)?)
    }
}

impl Executor for CreateMcpTokenCmd {
    async fn run(self) -> anyhow::Result<()> {
        println!("{}", self.create_token()?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_created_token_is_valid_for_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = CreateMcpTokenCmd::parse_from([
            "create-mcp-token",
            "--data-dir",
            dir.path().to_str().unwrap(),
            "--name",
            "notebook",
            "--validity",
            "30 days",
        ]);
        let token = cmd.create_token().unwrap();
        let claim = McpTokenManager::from_data_dir(dir.path())
            .unwrap()
            .validate(&token)
            .unwrap();
        assert_eq!(claim.label, "notebook");
        assert_eq!(claim.exp - claim.iat, 30 * 24 * 3600);
    }
}
