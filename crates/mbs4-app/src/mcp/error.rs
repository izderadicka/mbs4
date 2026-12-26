use rmcp::model::{ContentBlock, IntoContents};
use tracing::error;

use crate::ebook_format::text::TextError;

/// Messages are read by the agent, details of internal errors are only logged.
#[derive(Debug, thiserror::Error)]
pub(super) enum ToolError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("Ebook not found")]
    EbookNotFound,
    #[error("No text can be extracted from this ebook")]
    NoText,
    #[error("Text of the ebook is still being prepared, try again shortly")]
    TextInProgress,
    #[error("Extraction of text from this ebook failed")]
    TextFailed,
    #[error("Ebook has no files")]
    NoFiles,
    #[error("Ebook has no source with this id")]
    SourceNotFound,
    #[error("Internal error")]
    Internal(#[source] anyhow::Error),
}

impl From<mbs4_dal::Error> for ToolError {
    fn from(e: mbs4_dal::Error) -> Self {
        match e {
            mbs4_dal::Error::RecordNotFound(_) => ToolError::EbookNotFound,
            e => ToolError::Internal(e.into()),
        }
    }
}

impl From<TextError> for ToolError {
    fn from(e: TextError) -> Self {
        match e {
            TextError::NoText => ToolError::NoText,
            TextError::InProgress => ToolError::TextInProgress,
            TextError::Failed => ToolError::TextFailed,
            TextError::Database(e) => e.into(),
        }
    }
}

impl From<tokio::task::JoinError> for ToolError {
    fn from(e: tokio::task::JoinError) -> Self {
        ToolError::Internal(e.into())
    }
}

impl IntoContents for ToolError {
    fn into_contents(self) -> Vec<ContentBlock> {
        if let ToolError::Internal(e) = &self {
            error!("MCP tool failed: {e:#}");
        }
        self.to_string().into_contents()
    }
}

#[cfg(test)]
mod tests {
    use rmcp::{handler::server::tool::IntoCallToolResult, model::CallToolResponse};

    use super::*;

    #[test]
    fn test_internal_error_hides_details() {
        let error = ToolError::Internal(anyhow::anyhow!("secret path"));
        let Ok(CallToolResponse::Complete(result)) = Err::<(), _>(error).into_call_tool_result()
        else {
            panic!("not a tool result");
        };
        let result = serde_json::to_value(result).unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(result["content"][0]["text"], "Internal error");
        assert!(!result.to_string().contains("secret path"));
    }
}
