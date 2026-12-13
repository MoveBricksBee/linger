//! Local OpenAI workflows support both managed ChatGPT and API key sign-in.
//! Account metadata is sufficient; never inspect or export the credentials.
use serde_json::Value;

pub(crate) const SIGNED_OUT: &str = "ChatGPT 未登录，请在官方客户端登录";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalAuth {
    Chatgpt,
    ApiKey,
}

pub(crate) fn local_auth(response: &Value) -> Option<LocalAuth> {
    match response["account"]["type"].as_str() {
        Some("chatgpt") => Some(LocalAuth::Chatgpt),
        Some("apiKey") => Some(LocalAuth::ApiKey),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_both_local_sign_in_methods_but_not_missing_accounts() {
        assert_eq!(local_auth(&json!({"account":{"type":"chatgpt"}})), Some(LocalAuth::Chatgpt));
        assert_eq!(local_auth(&json!({"account":{"type":"apiKey"},"requiresOpenaiAuth":true})), Some(LocalAuth::ApiKey));
        for account in [Value::Null, json!({}), json!({"type":"unknown"})] {
            assert_eq!(local_auth(&json!({"account":account})), None);
        }
    }
}
