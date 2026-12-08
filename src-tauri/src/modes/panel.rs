//! 面板分块注册表：哪一档摊开哪几块、随之能发哪些载荷字段。
//!
//! 这里其实是**三张表**。与隔壁的玩法注册表（[`super`]）不是一张；产品档
//! （[`product_modes`]）与功能档（[`app_modes`]）也不是一张。
//!
//! - 产品档说的是整个桌面当下在干哪一类事。本轮只有 `bridge`。
//!   标题栏不再单独选这一层——三项功能档都挂在它下面。
//! - 功能档说的是批量面板摊开哪几块、玩法定不定死。标题栏下拉选的是它：
//!   `mcp`（文案「桥接模式」）定死 `normal`，`retryMcp`（「重试MCP」）定死
//!   `retry`，`refund`（「对话退款」）定死 `refund`。三档都属于 `bridge`。
//!
//! 把「摊开哪些块」挂到 [`super::ModeDescriptor`] 上的话，`normal` 与 `retry`
//! 得各抄一份一模一样的清单，抄第三遍就会抄错。
//!
//! 前端据此渲染：一道 `lingerBlockOn(id)` 的闸取代原先写死的七道三元，
//! 载荷侧按 `payload_keys` 决定哪些键根本不发。新增一档 = 这里加一条记录。

use serde_json::{json, Value};

use super::{MODE_NORMAL, MODE_REFUND, MODE_RETRY};

/// 数量预设 5/10/20/50。
pub const BLOCK_COUNT_PRESETS: &str = "countPresets";
/// 发起节奏（快速 / 稳定）与发送节奏（逐个 / 齐发 + 间隔）。
///
/// **两者合成一块，是本表唯一改了颗粒度的地方。** 它们共用 `pacing` 这一个载荷键
/// （`launchDelayMs` / `warmupMs` / `burst` 是一个对象），拆成两块就得回答「只摊开
/// 一块时另外几位取什么」——那是个没人要的问题，答错了却会静默改掉这一批怎么跑。
pub const BLOCK_PACING: &str = "pacing";
/// 会话类型（Agent / Ask）。
pub const BLOCK_SESSION_TYPE: &str = "sessionType";
/// 提示词与名称模板块。
pub const BLOCK_TEMPLATE: &str = "template";
/// 会话模型与预热模型两个下拉，外加这个模型自己那几个参数旋钮。
pub const BLOCK_MODEL: &str = "model";
/// 「只创建，不发送」那颗按钮。
pub const BLOCK_CREATE_ONLY: &str = "createOnly";

/// 桥接模式：普通会话，面板只摊开模型。
pub const APP_MODE_MCP: &str = "mcp";
/// 重试MCP：重试对话，块与 [`APP_MODE_MCP`] 相同。
pub const APP_MODE_RETRY_MCP: &str = "retryMcp";
/// 对话退款：面板全摊开。
pub const APP_MODE_REFUND: &str = "refund";

/// 桥接模式：当前整套桌面能力（会话等待、Cursor 桥接、批量 MCP、对话退款）。
pub const PRODUCT_BRIDGE: &str = "bridge";

/// 面板上的一块。
///
/// 只留 id / label / payload_keys 三项，**不预先设计顺序与折叠**——真实档现在只有两个，
/// 且一个的 `blocks` 是空、另一个是全部，等于拿一个布尔的两端去验证一张表。
/// 第三档进来时多半不是「取子集」而是「有一块只有它有」，那时再谈排序也不迟。
#[derive(Debug, Clone)]
pub struct PanelBlock {
    pub id: &'static str,
    /// 面板上那一块的名字。报错时能指名道姓，也是烟测断言里的人话。
    pub label: &'static str,
    /// 这一块不摊开时，前端**不许发**的载荷键。
    pub payload_keys: &'static [&'static str],
}

impl PanelBlock {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "label": self.label,
            "payloadKeys": self.payload_keys,
        })
    }
}

/// 一个全局功能档。
#[derive(Debug, Clone)]
pub struct AppModeDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// 这一档属于哪个产品档。标题栏选的是功能档；产品档仍用来归类与留闸。
    pub product_id: &'static str,
    /// `Some(x)` = 这一档把玩法定死成 `x`；`None` = 由面板顶上那个「普通 / 重试」开关选。
    /// 标题栏三项目前都是 `Some`：钉死后顶上只剩对应那一颗按钮。
    ///
    /// 用可空字符串而不是带载荷的枚举，是为了钉死线上形状。这个 crate 一贯手写
    /// `to_json`，而带载荷的枚举一旦哪天顺手上了 serde derive，默认吐的是
    /// `{"Pinned":"refund"}`——PascalCase 外层键，直接违反既有的 camelCase 契约，
    /// 前端只会静默拿到 `undefined`。可空字符串没有这个自由度。
    pub pinned_mode_id: Option<&'static str>,
    pub blocks: &'static [&'static str],
}

impl AppModeDescriptor {
    fn to_json(&self) -> Value {
        let expanded: Vec<Value> = self
            .blocks
            .iter()
            .filter_map(|id| find_block(id))
            .map(|b| b.to_json())
            .collect();
        json!({
            "id": self.id,
            "label": self.label,
            "description": self.description,
            "productId": self.product_id,
            "pinnedModeId": self.pinned_mode_id,
            "blocks": expanded,
        })
    }
}

/// 一个产品档：功能档的归类层，本轮只有 `bridge`。
///
/// 与 [`AppModeDescriptor`] 拆开，是因为「整个桌面在干哪一类事」和「批量面板
/// 摊开哪几块」不是一对一——`bridge` 下面挂着 mcp / retryMcp / refund 三档。
#[derive(Debug, Clone)]
pub struct ProductModeDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

impl ProductModeDescriptor {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "label": self.label,
            "description": self.description,
        })
    }
}

/// 六块，就是今天那七道闸的显式化（发起 / 发送两道合成 [`BLOCK_PACING`]）。
///
/// **写成最笨的字面量数组，别用宏。** 烟测那两条断言要读这份 Rust 源
/// （Node 脚本正则捞，与 `patch_reads_session_mode_from_the_key_rust_sends` 同一个路子）：
/// 先从 `pub const BLOCK_… = "…"` 拿常量名到 id 的映射，再从本函数体里的 `id: BLOCK_…`
/// 拿真正注册了的那几个。改成宏生成，两条都得重接。
pub fn blocks() -> Vec<PanelBlock> {
    vec![
        PanelBlock {
            id: BLOCK_COUNT_PRESETS,
            label: "数量预设",
            // 空的：它只改 `count`，而 `count` 两档都发。于是这一块只被渲染那一维
            // 钉住，载荷那一维钉不住——知道就行，不必为此造约束。
            payload_keys: &[],
        },
        PanelBlock {
            id: BLOCK_PACING,
            label: "发起节奏 + 发送节奏",
            payload_keys: &["pacing"],
        },
        PanelBlock {
            id: BLOCK_SESSION_TYPE,
            label: "会话类型",
            payload_keys: &["sessionMode"],
        },
        PanelBlock {
            id: BLOCK_TEMPLATE,
            label: "提示词与名称模板",
            // `commandTemplate` 不在 `extra` 里，它是 `auto_chat_start` 的第六个位置参数
            // （见 `tauriBridge` 那两个 start 壳）。前端按同一张表判一次但单独传。
            payload_keys: &["titleTemplate", "commandTemplate"],
        },
        PanelBlock {
            id: BLOCK_MODEL,
            label: "会话模型",
            payload_keys: &["model", "maxMode", "modelParams", "warmupModel"],
        },
        PanelBlock {
            id: BLOCK_CREATE_ONLY,
            label: "只创建，不发送",
            payload_keys: &["submit"],
        },
    ]
}

pub fn find_block(id: &str) -> Option<PanelBlock> {
    blocks().into_iter().find(|b| b.id == id)
}

/// `mcp` 档也摊开的块。
///
/// 只有模型这一块。它与「这一批跑完要不要去请求退款」毫无关系——「用哪个模型、
/// 开不开 Max、参数怎么调」回答的是「这批会话怎么跑」，那是两档共同的问题。
/// 当初它只在退款档，是因为那一档定义成「全摊开」而不是因为它属于退款。
///
/// 摊开它不改变不选时的行为：`model` 空串 = 沿用 Cursor 当前模型、`maxMode` false、
/// `modelParams` 空数组，三者都与后端默认逐字相同。代价是 `mcp` 档的载荷不再与
/// 「退款链加进来之前」逐字一致——那个回归判据已经完成了它的使命，而「日常那一档
/// 里选不了模型」是每天都在付的代价。
const MCP_BLOCKS: &[&str] = &[BLOCK_MODEL];

const REFUND_BLOCKS: &[&str] = &[
    BLOCK_COUNT_PRESETS,
    BLOCK_PACING,
    BLOCK_SESSION_TYPE,
    BLOCK_TEMPLATE,
    BLOCK_MODEL,
    BLOCK_CREATE_ONLY,
];

/// 全局功能档清单。
///
/// **第一项是默认档，别调顺序。** 前端 `lingerLoadAppMode()` 把存下来的值拿来查表，
/// 查不到就落第一项；调了顺序，老用户存着的那个值会静默变成另一档。
/// `app_modes_first_is_the_default_one` 那条单测钉的就是这件事。
///
/// **`modeId` / `modeConfig` 挂在这里的 `pinned_mode_id` 上，不挂在任何块上。**
/// 挂到块上的话，「收起退款设置块」会变成「悄悄不发 `modeId`」，而后端那道闸
/// （`commands::refund_should_arm`）判的正是 `mode_id`——界面收起来了但次数照扣。
pub fn app_modes() -> Vec<AppModeDescriptor> {
    vec![
        AppModeDescriptor {
            id: APP_MODE_MCP,
            label: "桥接模式",
            description:
                "批量普通会话的最小面板：会话数量、仅发送序号、预览与网络切换，外加会话模型。",
            product_id: PRODUCT_BRIDGE,
            pinned_mode_id: Some(MODE_NORMAL),
            blocks: MCP_BLOCKS,
        },
        AppModeDescriptor {
            id: APP_MODE_RETRY_MCP,
            label: "重试MCP",
            description: "与桥接模式同一张最小面板，玩法定死为重试对话。",
            product_id: PRODUCT_BRIDGE,
            pinned_mode_id: Some(MODE_RETRY),
            blocks: MCP_BLOCKS,
        },
        AppModeDescriptor {
            id: APP_MODE_REFUND,
            label: "对话退款",
            description:
                "面板全摊开：节奏、会话类型、模板、模型与只创建不发送，批次停靠后请求退款。",
            product_id: PRODUCT_BRIDGE,
            pinned_mode_id: Some(MODE_REFUND),
            blocks: REFUND_BLOCKS,
        },
    ]
}

/// 产品档清单。
///
/// **第一项是默认档，别调顺序。** 前端 `lingerLoadProductMode()` 把存下来的值拿来查表，
/// 查不到就落第一项。`product_modes_first_is_the_default_one` 钉的就是这件事。
pub fn product_modes() -> Vec<ProductModeDescriptor> {
    vec![ProductModeDescriptor {
        id: PRODUCT_BRIDGE,
        label: "桥接模式",
        description: "会话等待、Cursor 桥接、批量 MCP 与对话退款。",
    }]
}

/// 面板要的全部配置，一次给完。
///
/// **连玩法注册表一起还回来，不再开第二条往返。** 前端三样都要：`modes` 里的 `fields`
/// 是退款设置块标签与占位符的唯一来源，`appModes` 是标题栏与块清单，`productModes`
/// 是产品归类。各自到达的话，会出现「块摊开了但里头的标签是空的」，
/// 前端那份缓存也得分多份、还要处理新旧不一致。
///
/// `list_modes` 保留为兼容壳，照 `auto_chat_start_retry` 的先例——既有调用点一处不改。
pub fn list_panel_config_json() -> Value {
    json!({
        "modes": super::list_modes_json(),
        "appModes": app_modes().iter().map(AppModeDescriptor::to_json).collect::<Vec<_>>(),
        "productModes": product_modes().iter().map(ProductModeDescriptor::to_json).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_mode(id: &str) -> AppModeDescriptor {
        app_modes()
            .into_iter()
            .find(|m| m.id == id)
            .unwrap_or_else(|| panic!("档 {id} 不在清单里"))
    }

    #[test]
    fn both_app_modes_are_registered_with_the_expected_blocks() {
        let modes = app_modes();
        let ids: Vec<&str> = modes.iter().map(|m| m.id).collect();
        assert_eq!(ids, vec![APP_MODE_MCP, APP_MODE_RETRY_MCP, APP_MODE_REFUND]);

        let mcp = app_mode(APP_MODE_MCP);
        // 模型是各档共同的问题，不是退款那一档的附属品；除它之外 mcp 仍是最小面板。
        assert_eq!(mcp.label, "桥接模式");
        assert_eq!(mcp.blocks, [BLOCK_MODEL], "mcp 档只该摊开模型这一块");
        assert_eq!(
            mcp.pinned_mode_id,
            Some(MODE_NORMAL),
            "桥接模式钉死普通会话"
        );
        assert_eq!(mcp.product_id, PRODUCT_BRIDGE);

        let retry = app_mode(APP_MODE_RETRY_MCP);
        assert_eq!(retry.label, "重试MCP");
        assert_eq!(retry.blocks, [BLOCK_MODEL], "retryMcp 档块与 mcp 相同");
        assert_eq!(retry.pinned_mode_id, Some(MODE_RETRY));
        assert_eq!(retry.product_id, PRODUCT_BRIDGE);

        let refund = app_mode(APP_MODE_REFUND);
        assert_eq!(refund.label, "对话退款");
        assert_eq!(refund.blocks.len(), blocks().len(), "refund 档该六块全给");
        assert_eq!(refund.pinned_mode_id, Some(MODE_REFUND));
        assert_eq!(refund.product_id, PRODUCT_BRIDGE);
    }

    /// 前端「存下来的产品档查不到就落第一项」靠的是这个顺序。
    #[test]
    fn product_modes_first_is_the_default_one() {
        assert_eq!(product_modes()[0].id, PRODUCT_BRIDGE);
        assert_eq!(product_modes().len(), 1);
    }

    /// 每个功能档都得挂在一张真实的产品档上。挂空或挂错，标题栏选中桥接
    /// 时会漏掉一块功能，或者一块功能无家可归。
    #[test]
    fn every_app_mode_belongs_to_a_registered_product() {
        let products: Vec<&str> = product_modes().iter().map(|p| p.id).collect();
        for mode in app_modes() {
            assert!(
                products.contains(&mode.product_id),
                "档 {} 挂在不存在的产品档 {}",
                mode.id,
                mode.product_id
            );
        }
    }

    /// 前端「存下来的值查不到就落第一项」靠的是这个顺序。调了顺序，
    /// 老用户的默认档会静默变成退款——而那一档是要花钱的。
    #[test]
    fn app_modes_first_is_the_default_one() {
        assert_eq!(app_modes()[0].id, APP_MODE_MCP);
    }

    /// 没有孤儿块：`blocks()` 里的每个 id 至少被一个档引用。
    /// 有孤儿的话，烟测那条「每个 id 都得有闸」会逼前端写一个永远为假的闸。
    #[test]
    fn every_block_is_referenced_by_some_app_mode() {
        let modes = app_modes();
        for block in blocks() {
            assert!(
                modes.iter().any(|m| m.blocks.contains(&block.id)),
                "块 {} 没有任何档引用",
                block.id
            );
        }
    }

    /// 定死的玩法得真在玩法注册表里。
    ///
    /// 前端拿 `pinnedModeId` 回 `modes` 里查 `withRetry`，据此决定面板顶上那个
    /// 「普通会话 / 重试对话」开关摆哪一个、这一批走哪条 start 命令。查不到的话
    /// 它只能退化成「普通」——一个看不见的默认值，而不是一次报错。
    #[test]
    fn a_pinned_play_mode_must_exist_in_the_play_registry() {
        for mode in app_modes() {
            let Some(pinned) = mode.pinned_mode_id else {
                continue;
            };
            assert!(
                super::super::find(pinned).is_some(),
                "档 {} 定死了不存在的玩法 {pinned}",
                mode.id
            );
        }
    }

    /// 反方向：档引用的 id 得真在 `blocks()` 里。
    ///
    /// **常量拦不住这一条。** 拼写错误确实是编译错误，但「常量有了、却忘了往
    /// `blocks()` 里加一条」照样编译通过，而那一块会在 `to_json` 里被 `filter_map`
    /// 静默丢掉——前端永远等不到它。
    #[test]
    fn every_referenced_block_exists() {
        for mode in app_modes() {
            for id in mode.blocks {
                assert!(
                    find_block(id).is_some(),
                    "档 {} 引用了不存在的块 {id}",
                    mode.id
                );
            }
        }
    }

    /// 同一个载荷键不被两块同时认领——认领两次等于关掉一块另一块还在发。
    #[test]
    fn payload_keys_are_claimed_by_at_most_one_block() {
        let all = blocks();
        for (i, a) in all.iter().enumerate() {
            for b in all.iter().skip(i + 1) {
                for key in a.payload_keys {
                    assert!(
                        !b.payload_keys.contains(key),
                        "载荷键 {key} 被 {} 与 {} 同时认领",
                        a.id,
                        b.id
                    );
                }
            }
        }
    }

    /// 形状钉死：camelCase，块内联展开，`pinnedModeId` 是字符串或 null——
    /// 不是 `{"Pinned":"refund"}` 那种带载荷枚举的形状。
    #[test]
    fn panel_config_shape_is_camel_case_and_inlines_blocks() {
        let json = list_panel_config_json();
        let app_modes = json["appModes"].as_array().expect("appModes 该是数组");
        assert_eq!(app_modes.len(), 3);
        let product_modes = json["productModes"]
            .as_array()
            .expect("productModes 该是数组");
        assert_eq!(product_modes.len(), 1);
        assert_eq!(product_modes[0]["id"], json!(PRODUCT_BRIDGE));
        assert_eq!(product_modes[0]["label"], json!("桥接模式"));

        assert_eq!(app_modes[0]["id"], json!(APP_MODE_MCP));
        assert_eq!(app_modes[0]["pinnedModeId"], json!(MODE_NORMAL));
        assert_eq!(app_modes[1]["id"], json!(APP_MODE_RETRY_MCP));
        assert_eq!(app_modes[1]["pinnedModeId"], json!(MODE_RETRY));
        assert_eq!(app_modes[2]["id"], json!(APP_MODE_REFUND));
        assert_eq!(app_modes[2]["pinnedModeId"], json!(MODE_REFUND));
        assert_eq!(app_modes[0]["productId"], json!(PRODUCT_BRIDGE));
        assert_eq!(app_modes[1]["productId"], json!(PRODUCT_BRIDGE));
        assert_eq!(app_modes[2]["productId"], json!(PRODUCT_BRIDGE));

        let refund_blocks = app_modes[2]["blocks"].as_array().expect("blocks 该是数组");
        assert_eq!(refund_blocks.len(), blocks().len());
        let first = &refund_blocks[0];
        assert_eq!(first["id"], json!(BLOCK_COUNT_PRESETS));
        assert!(first["label"].is_string(), "块要带人话标签");
        assert!(
            first["payloadKeys"].is_array(),
            "键名得是 camelCase 的 payloadKeys"
        );

        let pacing = refund_blocks
            .iter()
            .find(|b| b["id"] == json!(BLOCK_PACING))
            .expect("pacing 块");
        assert_eq!(pacing["payloadKeys"], json!(["pacing"]));
    }

    /// `modes` 那一半必须与既有 `list_modes()` 逐字相同：它是同一份数据的搬运，
    /// 不是第二个数据源。漂了的话前端两处会看到两套 schema。
    #[test]
    fn panel_config_carries_the_play_mode_registry_verbatim() {
        assert_eq!(
            list_panel_config_json()["modes"],
            super::super::list_modes_json()
        );
    }
}
