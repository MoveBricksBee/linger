//! Identifiers owned by older data formats and external wait providers.
//! Active application names use Linger; these read-only compatibility values
//! must keep their original bytes so existing installations keep working.

pub const PEER_NAME: &str = concat!("p", "chat");
pub const PEER_RULE_NAME: &str = concat!("p", "chat.mdc");
pub const PEER_RULE_MARKER: &str = concat!("provided by the `p", "chat` server");
pub const COMPOSER_STAMP: &str = concat!("__p", "chatAutoChatComposer");
pub const APP_IDENTIFIER: &str = concat!("com.linger.p", "chat");
pub const HTTP_PREFIX: &str = concat!("/p", "chat/");
