//! 退款链自己的配置与凭证落盘：`<app_data_dir>/refund.json`。
//!
//! **为什么不进 `settings.json`**：`store::Settings` 是「字段名与前端契约逐字对齐」的
//! 那份镜像，而且带 `extra` 透传、是导出/同步的候选。凭证一旦混进去，哪天加个
//! 「导出设置」就顺手把账号完整登录态导出去了。一个独立文件，也让「这个文件绝不能进
//! 任何导出路径」这句话有地方可说。
//!
//! **这比扩展用的 SecretStorage 弱**：那是操作系统钥匙串，这是同一份权限下的明文 JSON。
//! 写在这里是为了不假装等价。升级路径是引 `keyring`（Windows 走凭据管理器）。
//!
//! 为此配了两条硬约束，两条都有单测盯着：
//! - 机密字段一律手写 `Debug` 打掩码，不 `derive`；
//! - 对外（前端 / 日志）只出掩码，完整值只在真正要发出去的那一刻取。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::auth::mask_secret;
use super::endpoint::DEFAULT_REQUEST_BODY;

pub const REFUND_FILE: &str = "refund.json";

/// 两条老线路的地址。**只用于迁移**：面板改成自由填地址之后，已经存着
/// `provider` 的那些用户得换算成一个具体地址，否则升级上来就是一格空白，
/// 而空白意味着「这一批照跑但不退款」。新用户不会碰到这两个常量。
const LEGACY_AOZAI_URL: &str = "https://getdoubao.com/api/v1/process";
const LEGACY_HENXIN_URL: &str = "https://ctk.hxfwq.com/api/v1/process";

/// 延迟秒数上限。跟扩展面板上那个输入框的 `max` 一致。
pub const MAX_DELAY_SECONDS: u32 = 3600;

/// 等回复上限（秒）的取值范围。上限要留足「agent 真去干活」的余量：
/// 探针发给的那一端是个受规则约束的 agent，可能先跑一串工具调用才回话。
pub const MIN_REPLY_TIMEOUT_SECONDS: u32 = 10;
pub const MAX_REPLY_TIMEOUT_SECONDS: u32 = 1800;
/// 用量稳定窗口（秒）的取值范围。
pub const MIN_SETTLE_SECONDS: u32 = 1;
pub const MAX_SETTLE_SECONDS: u32 = 120;

/// 非机密项。可以随便打日志、随便发给前端。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefundConfig {
    pub enabled: bool,
    pub delay_seconds: u32,
    /// 退款 API 的完整地址，用户填。空串 = 没填，这条链不会发任何东西。
    pub service_url: String,
    /// 请求体模板，用户填。占位符见 [`super::endpoint`]。
    pub request_body: String,
    /// 退款出结论之后核对用量，见 `crate::screen`。
    pub screen_enabled: bool,
    /// 探针文本。空串 = 用 [`crate::modes::DEFAULT_PROBE_TEXT`]。
    pub screen_probe_text: String,
    pub screen_reply_timeout_seconds: u32,
    pub screen_settle_seconds: u32,
}

impl Default for RefundConfig {
    fn default() -> Self {
        Self {
            // 缺省关闭。不开启时这条链一行网络代码都不会跑。
            enabled: false,
            delay_seconds: 4,
            // 地址**没有出厂默认值**：默认填一个就等于默认把 Cursor 登录态发给某一家。
            service_url: String::new(),
            request_body: DEFAULT_REQUEST_BODY.to_string(),
            screen_enabled: false,
            screen_probe_text: String::new(),
            screen_reply_timeout_seconds: 180,
            screen_settle_seconds: 7,
        }
    }
}

impl RefundConfig {
    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "delaySeconds": self.delay_seconds,
            "serviceUrl": self.service_url,
            "requestBody": self.request_body,
            "screenEnabled": self.screen_enabled,
            "screenProbeText": self.effective_probe_text(),
            "screenReplyTimeoutSeconds": self.screen_reply_timeout_seconds,
            "screenSettleSeconds": self.screen_settle_seconds,
        })
    }

    /// 真正发出去的那句探针。
    ///
    /// 空串回落到默认值，**不是为了省事**：那句话里「不要调用任何工具」的约束是
    /// 功能正确性的一部分（见 `modes::DEFAULT_PROBE_TEXT`），用户把输入框清空之后
    /// 发一句空消息出去，甄别量到的就不是「回一句话的成本」了。
    pub fn effective_probe_text(&self) -> String {
        let trimmed = self.screen_probe_text.trim();
        if trimmed.is_empty() {
            crate::modes::DEFAULT_PROBE_TEXT.to_string()
        } else {
            trimmed.to_string()
        }
    }
}

/// 机密。**不 `derive(Debug)`**——derive 出来的那份迟早会被某处 `{:?}` 打进日志。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RefundSecrets {
    /// 用户填的 `USER_ID::JWT`。
    pub manual_token: String,
    /// 卡密。地址改成自由填之后只剩一份——「哪张卡配哪条线路」这个问题
    /// 随线路选择一起没了，换地址时卡密要不要换由用户自己决定。
    pub card_code: String,
}

impl std::fmt::Debug for RefundSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefundSecrets")
            .field("manual_token", &mask_secret(&self.manual_token))
            .field("card_code", &mask_secret(&self.card_code))
            .finish()
    }
}

impl RefundSecrets {
    pub fn set_card(&mut self, code: &str) {
        self.card_code = code.trim().to_string();
    }

    /// 发给前端的形状：**只有掩码与「填没填」，没有原文**。
    /// 前端不需要原文——它唯一要做的是显示和提交，提交时发的是用户新输入的那一份。
    pub fn to_masked_json(&self) -> Value {
        json!({
            "manualToken": {
                "present": !self.manual_token.is_empty(),
                "mask": mask_secret(&self.manual_token),
            },
            "card": {
                "present": !self.card_code.is_empty(),
                "mask": mask_secret(&self.card_code),
            },
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefundStore {
    pub config: RefundConfig,
    pub secrets: RefundSecrets,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RefundFile {
    enabled: bool,
    delay_seconds: Option<u32>,
    service_url: Option<String>,
    request_body: Option<String>,
    manual_token: String,
    card_code: Option<String>,
    /// 只在读老文件时有值：线路名与「按线路各存一份」的卡密表。见 [`migrate_endpoint`]。
    provider: Option<String>,
    cards: BTreeMap<String, String>,
    screen_enabled: bool,
    screen_probe_text: String,
    screen_reply_timeout_seconds: Option<u32>,
    screen_settle_seconds: Option<u32>,
}

/// 老文件（按线路存）→ 新形状（自由地址 + 单张卡密）。
///
/// 只在新字段缺席时才看老字段：用户在新版里把地址清空是一个**有意的选择**
/// （意思是「先别发」），不能被迁移逻辑当成「没填过」又塞回去。
fn migrate_endpoint(file: &RefundFile) -> (String, String) {
    if let Some(url) = &file.service_url {
        let card = file.card_code.clone().unwrap_or_default();
        return (url.trim().to_string(), card);
    }
    let provider = file.provider.as_deref().unwrap_or("");
    let url = match provider {
        "henxin" => LEGACY_HENXIN_URL,
        // 认不出的线路名跟着落到出厂那条，与改版前 `normalize_provider` 同一个口径。
        _ => LEGACY_AOZAI_URL,
    };
    // 卡密取「当时选中的那条线路」那张。取错的话表现是「填了卡密却报没填」，
    // 比空着更难猜。
    let card = file
        .card_code
        .clone()
        .or_else(|| file.cards.get(provider).cloned())
        .or_else(|| file.cards.get("aozai").cloned())
        .unwrap_or_default();
    (url.to_string(), card)
}

impl RefundStore {
    pub fn path_in(dir: &Path) -> PathBuf {
        dir.join(REFUND_FILE)
    }

    /// 读不到、读坏了都退回默认值。凭证文件损坏不该让 app 起不来——
    /// 那会把「退款链坏了」升级成「整个软件打不开」。
    pub fn load(dir: &Path) -> Self {
        let Ok(text) = fs::read_to_string(Self::path_in(dir)) else {
            return Self::default();
        };
        let Ok(file) = serde_json::from_str::<RefundFile>(&text) else {
            return Self::default();
        };
        let defaults = RefundConfig::default();
        let (service_url, card_code) = migrate_endpoint(&file);
        Self {
            config: RefundConfig {
                enabled: file.enabled,
                delay_seconds: file
                    .delay_seconds
                    .unwrap_or(defaults.delay_seconds)
                    .min(MAX_DELAY_SECONDS),
                service_url,
                request_body: file
                    .request_body
                    .filter(|body| !body.trim().is_empty())
                    .unwrap_or(defaults.request_body),
                screen_enabled: file.screen_enabled,
                screen_probe_text: file.screen_probe_text,
                screen_reply_timeout_seconds: file
                    .screen_reply_timeout_seconds
                    .unwrap_or(defaults.screen_reply_timeout_seconds)
                    .clamp(MIN_REPLY_TIMEOUT_SECONDS, MAX_REPLY_TIMEOUT_SECONDS),
                screen_settle_seconds: file
                    .screen_settle_seconds
                    .unwrap_or(defaults.screen_settle_seconds)
                    .clamp(MIN_SETTLE_SECONDS, MAX_SETTLE_SECONDS),
            },
            secrets: RefundSecrets {
                manual_token: file.manual_token,
                card_code,
            },
        }
    }

    /// 先写临时文件再 rename：写到一半断电不会留下一个半截的凭证文件，
    /// 而半截文件的表现是「卡密突然没了」，排查起来比想象中费劲。
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        fs::create_dir_all(dir)?;
        let file = RefundFile {
            enabled: self.config.enabled,
            delay_seconds: Some(self.config.delay_seconds),
            service_url: Some(self.config.service_url.clone()),
            request_body: Some(self.config.request_body.clone()),
            manual_token: self.secrets.manual_token.clone(),
            card_code: Some(self.secrets.card_code.clone()),
            // 老字段写回空值：留着会让下一次 load 又走一遍迁移，把用户改过的地址
            // 覆盖回线路的出厂地址。
            provider: None,
            cards: BTreeMap::new(),
            screen_enabled: self.config.screen_enabled,
            // 存原样（可能是空串），不存回落值——用户清空输入框的意思是「用默认的」，
            // 把当时的默认值固化进文件，以后改默认值就改不动他了。
            screen_probe_text: self.config.screen_probe_text.clone(),
            screen_reply_timeout_seconds: Some(self.config.screen_reply_timeout_seconds),
            screen_settle_seconds: Some(self.config.screen_settle_seconds),
        };
        let text = serde_json::to_string_pretty(&file)?;
        let target = Self::path_in(dir);
        let temp = target.with_extension("json.tmp");
        fs::write(&temp, text)?;
        fs::rename(&temp, &target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RefundStore {
        RefundStore {
            config: RefundConfig {
                enabled: true,
                delay_seconds: 10,
                service_url: "https://example.test/api/v1/process".into(),
                request_body: r#"{"token": "{{token}}", "note": "x"}"#.into(),
                screen_enabled: true,
                screen_probe_text: "自定义探针".into(),
                screen_reply_timeout_seconds: 240,
                screen_settle_seconds: 9,
            },
            secrets: RefundSecrets {
                manual_token: "user_01ABCDEF::eyJhbGciOiJIUzI1NiJ9.payload.signature".into(),
                card_code: "CARD-0123456789".into(),
            },
        }
    }

    #[test]
    fn a_round_trip_keeps_both_halves_intact() {
        let dir = std::env::temp_dir().join(format!("linger-refund-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = sample();
        store.save(&dir).unwrap();
        assert_eq!(RefundStore::load(&dir), store);

        // 写完不该留下临时文件。
        assert!(!RefundStore::path_in(&dir)
            .with_extension("json.tmp")
            .exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_file_degrades_to_defaults_instead_of_taking_the_app_down() {
        let dir = std::env::temp_dir().join(format!("linger-refund-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(RefundStore::path_in(&dir), "{ not json").unwrap();
        let loaded = RefundStore::load(&dir);
        assert_eq!(loaded, RefundStore::default());
        // 缺省关闭：不开启时这条链一行网络代码都不会跑。
        assert!(!loaded.config.enabled);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_out_of_range_delay_is_clamped_on_load() {
        let dir = std::env::temp_dir().join(format!("linger-refund-clamp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            RefundStore::path_in(&dir),
            r#"{"enabled":true,"delaySeconds":999999}"#,
        )
        .unwrap();
        let loaded = RefundStore::load(&dir);
        assert_eq!(loaded.config.delay_seconds, MAX_DELAY_SECONDS);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_probe_text_falls_back_to_the_constrained_default() {
        // 那句「不要调用任何工具」是功能正确性的一部分：不拦着的话，收到探针的
        // agent 可能先跑一串工具调用，甄别量到的就不是「回一句话的成本」了。
        // 所以空串必须回落，而**存的时候仍然存空串**——把当时的默认值固化进文件，
        // 以后改默认值就改不动这个用户了。
        let mut config = RefundConfig::default();
        assert_eq!(
            config.effective_probe_text(),
            crate::modes::DEFAULT_PROBE_TEXT
        );
        config.screen_probe_text = "   ".into();
        assert_eq!(
            config.effective_probe_text(),
            crate::modes::DEFAULT_PROBE_TEXT
        );

        config.screen_probe_text = "  自己写的  ".into();
        assert_eq!(config.effective_probe_text(), "自己写的");

        let dir = std::env::temp_dir().join(format!("linger-refund-probe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = RefundStore {
            config: RefundConfig {
                screen_probe_text: String::new(),
                ..RefundConfig::default()
            },
            ..RefundStore::default()
        };
        store.save(&dir).unwrap();
        assert_eq!(RefundStore::load(&dir).config.screen_probe_text, "");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn out_of_range_screening_timings_are_clamped_on_load() {
        let dir = std::env::temp_dir().join(format!("linger-refund-screen-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            RefundStore::path_in(&dir),
            r#"{"screenReplyTimeoutSeconds":1,"screenSettleSeconds":9999}"#,
        )
        .unwrap();
        let loaded = RefundStore::load(&dir);
        assert_eq!(
            loaded.config.screen_reply_timeout_seconds,
            MIN_REPLY_TIMEOUT_SECONDS
        );
        assert_eq!(loaded.config.screen_settle_seconds, MAX_SETTLE_SECONDS);
        // 缺省关闭，与退款主开关同一套路。
        assert!(!loaded.config.screen_enabled);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn neither_debug_nor_the_frontend_payload_ever_carries_a_full_secret() {
        let store = sample();
        let token = &store.secrets.manual_token;
        let card = &store.secrets.card_code;

        // 这一条才是手写 Debug 的理由：`{:?}` 会出现在任何一处随手加的日志里。
        let printed = format!("{:?}", store.secrets);
        assert!(!printed.contains(token), "Debug 漏了凭证：{printed}");
        assert!(!printed.contains(card), "Debug 漏了卡密：{printed}");

        // 发给前端的那份同理：前端只需要「填没填」和一段掩码。
        let payload = store.secrets.to_masked_json().to_string();
        assert!(!payload.contains(token), "前端载荷漏了凭证：{payload}");
        assert!(!payload.contains(card), "前端载荷漏了卡密：{payload}");
        assert!(payload.contains("\"present\":true"));

        // RefundStore 自身的 Debug 是 derive 的，但它套的是手写 Debug 的 RefundSecrets。
        let whole = format!("{store:?}");
        assert!(!whole.contains(token), "外层 Debug 漏了凭证：{whole}");
    }

    /// 存着旧「线路」的文件升级上来，得换算成一个能用的地址与那条线路的卡密。
    /// 换不出来的话，用户开着自动请求升上来就是「照跑但不退款」，界面上还看不出异常。
    #[test]
    fn an_old_provider_file_migrates_to_a_concrete_url_and_the_matching_card() {
        let dir = std::env::temp_dir().join(format!("linger-refund-mig-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            RefundStore::path_in(&dir),
            r#"{"enabled":true,"provider":"henxin","cards":{"aozai":"CARD-A","henxin":"CARD-H"}}"#,
        )
        .unwrap();
        let loaded = RefundStore::load(&dir);
        assert_eq!(loaded.config.service_url, LEGACY_HENXIN_URL);
        assert_eq!(loaded.secrets.card_code, "CARD-H");
        // 参数缺席时给出厂那份，而不是空串——空串发出去只会换回一句 400。
        assert_eq!(loaded.config.request_body, DEFAULT_REQUEST_BODY);

        // 存回去之后老字段不再留着：留着的话下一次 load 又走一遍迁移，
        // 把用户改过的地址覆盖回线路的出厂地址。
        loaded.save(&dir).unwrap();
        let text = fs::read_to_string(RefundStore::path_in(&dir)).unwrap();
        assert!(!text.contains("henxin"), "老线路名还留在文件里：{text}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 新版里把地址清空是个**有意的选择**（先别发），迁移不能把它当成「没填过」。
    #[test]
    fn an_empty_url_in_the_new_shape_is_kept_empty() {
        let dir = std::env::temp_dir().join(format!("linger-refund-empty-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            RefundStore::path_in(&dir),
            r#"{"serviceUrl":"","provider":"aozai","cards":{"aozai":"CARD-A"}}"#,
        )
        .unwrap();
        assert_eq!(RefundStore::load(&dir).config.service_url, "");
        // 出厂配置同理：地址空着，不预置任何一家。
        assert_eq!(RefundConfig::default().service_url, "");
        let _ = fs::remove_dir_all(&dir);
    }
}
