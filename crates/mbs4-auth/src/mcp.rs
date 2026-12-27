use std::{
    path::Path,
    time::{Duration, SystemTime},
};

use jsonwebtoken::{decode, encode, Header, Validation};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::{
    error::Result,
    secret::{load_or_create_secret, Secret, SECRET_LEN},
    token::Keys,
    Error,
};

pub const MCP_TOKEN_PREFIX: &str = "mbs4_mcp_";
pub const MCP_SECRET_FILE: &str = "mcp-secret";
pub const DOWNLOAD_LINK_VALIDITY: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpClaim {
    /// Only identifies the token in logs
    pub label: String,
    pub iat: u64,
    pub exp: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadKind {
    Text,
    Original,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadClaim {
    pub source_id: i64,
    /// Version of the source, so the link does not work after the source is changed
    pub version: i64,
    pub kind: DownloadKind,
    pub exp: u64,
}

/// Tokens for the MCP endpoint and for its download links, each signed with a different key.
pub struct McpTokenManager {
    access: Keys,
    download: Keys,
}

impl McpTokenManager {
    pub fn new(secret: &Secret) -> Self {
        let (access, download) = secret.split_at(SECRET_LEN / 2);
        Self {
            access: Keys::new(access),
            download: Keys::new(download),
        }
    }

    pub fn from_data_dir(data_dir: &Path) -> std::io::Result<Self> {
        load_or_create_secret(&data_dir.join(MCP_SECRET_FILE)).map(|secret| Self::new(&secret))
    }

    pub fn issue(&self, label: impl Into<String>, validity: Duration) -> Result<String> {
        let now = SystemTime::now();
        let claim = McpClaim {
            label: label.into(),
            iat: timestamp(now)?,
            exp: expiry(now, validity)?,
        };
        Ok(format!("{MCP_TOKEN_PREFIX}{}", sign(&self.access, &claim)?))
    }

    pub fn validate(&self, token: &str) -> Result<McpClaim> {
        let jwt = token
            .strip_prefix(MCP_TOKEN_PREFIX)
            .ok_or(Error::McpTokenError("Not an MCP token"))?;
        verify(&self.access, jwt)
    }

    pub fn issue_download(
        &self,
        source_id: i64,
        version: i64,
        kind: DownloadKind,
    ) -> Result<String> {
        let claim = DownloadClaim {
            source_id,
            version,
            kind,
            exp: expiry(SystemTime::now(), DOWNLOAD_LINK_VALIDITY)?,
        };
        sign(&self.download, &claim)
    }

    pub fn validate_download(&self, token: &str) -> Result<DownloadClaim> {
        verify(&self.download, token)
    }
}

fn sign(keys: &Keys, claim: &impl Serialize) -> Result<String> {
    Ok(encode(&Header::default(), claim, &keys.encoding)?)
}

fn verify<T: DeserializeOwned>(keys: &Keys, token: &str) -> Result<T> {
    Ok(decode(token, &keys.decoding, &Validation::default())?.claims)
}

fn expiry(now: SystemTime, validity: Duration) -> Result<u64> {
    now.checked_add(validity)
        .ok_or(Error::McpTokenError("Validity is too long"))
        .and_then(timestamp)
}

fn timestamp(time: SystemTime) -> Result<u64> {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Error::McpTokenError("Invalid system time"))
}

#[cfg(test)]
mod tests {
    use jsonwebtoken::errors::ErrorKind;
    use mbs4_types::claim::{ApiClaim, Role};

    use super::*;
    use crate::token::TokenManager;

    const HOUR: Duration = Duration::from_secs(3600);

    fn secret() -> Secret {
        std::array::from_fn(|i| i as u8)
    }

    fn manager() -> McpTokenManager {
        McpTokenManager::new(&secret())
    }

    fn assert_expired<T: std::fmt::Debug>(res: Result<T>) {
        match res.unwrap_err() {
            Error::JwtError(e) => assert_eq!(e.kind(), &ErrorKind::ExpiredSignature),
            e => panic!("Unexpected error: {e}"),
        }
    }

    #[test]
    fn test_mcp_token() {
        let token = manager().issue("notebook", HOUR).unwrap();
        assert!(token.starts_with("mbs4_mcp_"));
        let claim = manager().validate(&token).unwrap();
        assert_eq!(claim.label, "notebook");
        assert_eq!(claim.exp, claim.iat + 3600);
    }

    #[test]
    fn test_mcp_token_without_prefix_is_rejected() {
        let token = manager().issue("notebook", HOUR).unwrap();
        let jwt = token.strip_prefix(MCP_TOKEN_PREFIX).unwrap();
        assert!(manager().validate(jwt).is_err());
    }

    #[test]
    fn test_expired_tokens_are_rejected() {
        let manager = manager();
        let claim = McpClaim {
            label: "notebook".into(),
            iat: 0,
            exp: 1,
        };
        let token = sign(&manager.access, &claim).unwrap();
        assert_expired(manager.validate(&format!("{MCP_TOKEN_PREFIX}{token}")));

        let claim = DownloadClaim {
            source_id: 1,
            version: 1,
            kind: DownloadKind::Text,
            exp: 1,
        };
        assert_expired(manager.validate_download(&sign(&manager.download, &claim).unwrap()));
    }

    #[test]
    fn test_too_long_validity_is_rejected() {
        assert!(manager().issue("notebook", Duration::MAX).is_err());
    }

    #[test]
    fn test_download_token() {
        let token = manager()
            .issue_download(42, 3, DownloadKind::Original)
            .unwrap();
        let claim = manager().validate_download(&token).unwrap();
        assert_eq!(claim.source_id, 42);
        assert_eq!(claim.version, 3);
        assert_eq!(claim.kind, DownloadKind::Original);
    }

    #[test]
    fn test_access_and_download_keys_differ() {
        #[derive(Serialize)]
        struct AnyClaim {
            label: &'static str,
            iat: u64,
            source_id: i64,
            version: i64,
            kind: DownloadKind,
            exp: u64,
        }
        let claim = AnyClaim {
            label: "notebook",
            iat: 0,
            source_id: 1,
            version: 1,
            kind: DownloadKind::Text,
            exp: expiry(SystemTime::now(), HOUR).unwrap(),
        };
        let manager = manager();
        let access = sign(&manager.access, &claim).unwrap();
        let download = sign(&manager.download, &claim).unwrap();
        let prefixed = |jwt: &str| format!("{MCP_TOKEN_PREFIX}{jwt}");

        assert!(manager.validate(&prefixed(&access)).is_ok());
        assert!(manager.validate_download(&download).is_ok());
        assert!(manager.validate(&prefixed(&download)).is_err());
        assert!(manager.validate_download(&access).is_err());
    }

    #[test]
    fn test_mcp_and_login_tokens_are_not_interchangeable() {
        // Even with a shared secret
        let secret = secret();
        let login = TokenManager::new(&secret[..32], &secret[32..], HOUR);
        let login_token = login
            .issue(ApiClaim::new_expired("1", [Role::Admin]))
            .unwrap();
        assert!(login.validate::<ApiClaim>(&login_token).is_ok());
        assert!(manager().validate(&login_token).is_err());
        assert!(manager()
            .validate(&format!("{MCP_TOKEN_PREFIX}{login_token}"))
            .is_err());

        let mcp_token = manager().issue("notebook", HOUR).unwrap();
        let jwt = mcp_token.strip_prefix(MCP_TOKEN_PREFIX).unwrap();
        assert!(login.validate::<ApiClaim>(&mcp_token).is_err());
        assert!(login.validate::<ApiClaim>(jwt).is_err());
    }

    #[test]
    fn test_new_secret_revokes_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let manager = || McpTokenManager::from_data_dir(dir.path()).unwrap();
        let token = manager().issue("notebook", HOUR).unwrap();
        assert!(manager().validate(&token).is_ok());

        std::fs::remove_file(dir.path().join(MCP_SECRET_FILE)).unwrap();
        assert!(manager().validate(&token).is_err());
    }
}
