use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::store::{Settings, Store};

const DEFAULTS: &str = "sessionClientDefaults";
const SOURCE: &str = include_str!("client_catalog.json");

pub(crate) fn inventory() -> &'static Value {
    static CATALOG: OnceLock<Value> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(SOURCE).expect("valid built-in client catalog"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Product {
    id: String,
    variants: Vec<Variant>,
    session_picker: Option<Picker>,
}

#[derive(Deserialize)]
struct Picker {
    name: String,
    vendor: String,
    order: u8,
}

#[derive(Deserialize)]
struct Variant {
    id: String,
    name: String,
    kind: String,
    engine: Option<String>,
}

fn session_products() -> &'static [Product] {
    static PRODUCTS: OnceLock<Vec<Product>> = OnceLock::new();
    PRODUCTS.get_or_init(|| {
        let mut products: Vec<Product> =
            serde_json::from_value(inventory()["products"].clone()).expect("valid client products");
        products.retain(|product| {
            product.session_picker.is_some() && product.variants.iter().any(|v| v.engine.is_some())
        });
        products.sort_by_key(|product| product.session_picker.as_ref().unwrap().order);
        products
    })
}

fn selected_variant<'a>(product: &'a Product, settings: &Settings) -> &'a Variant {
    let saved = settings
        .extra
        .get(DEFAULTS)
        .and_then(|v| v[&product.id].as_str());
    product
        .variants
        .iter()
        .filter(|v| v.engine.is_some())
        .find(|v| Some(v.id.as_str()) == saved)
        .unwrap_or_else(|| {
            product
                .variants
                .iter()
                .find(|v| v.engine.is_some())
                .unwrap()
        })
}

/// Lightweight shared PC/phone projection. Program paths and discovery-only
/// entries are only needed by the desktop inventory.
pub(crate) fn session_clients(store: &Store) -> Value {
    store.read(|data| {
        Value::Array(
            session_products()
                .iter()
                .map(|product| {
                    let picker = product.session_picker.as_ref().unwrap();
                    let engines: Vec<_> = product
                        .variants
                        .iter()
                        .filter_map(|v| v.engine.as_deref())
                        .collect();
                    let selected = selected_variant(product, &data.settings);
                    json!({
                        "id": product.id, "name": picker.name, "vendor": picker.vendor,
                        "engines": engines, "defaultEngine": selected.engine,
                        "defaultVariant": selected.id, "defaultKind": selected.kind,
                    })
                })
                .collect(),
        )
    })
}

/// The stored platform/ID belongs to the original adapter. In particular,
/// external Codex MCP histories can carry "chatgpt" without a desktop binding.
pub(crate) fn session_form(session: &crate::store::Session) -> Option<String> {
    let engine = crate::workflows::adapter::session_engine(session)?;
    if engine == "chatgpt" && !session.extra.contains_key("pageThreadId") {
        return None;
    }
    let variant = session_products()
        .iter()
        .flat_map(|product| &product.variants)
        .find(|variant| variant.engine.as_deref() == Some(engine))?;
    let suffix = if variant.kind == "cli" {
        "CLI"
    } else {
        "桌面版"
    };
    Some(if variant.name.ends_with(suffix) || engine == crate::platforms::kiro_ide::PLATFORM {
        variant.name.clone()
    } else {
        format!("{} {suffix}", variant.name)
    })
}

pub(crate) fn set_default(store: &Store, product_id: &str, variant_id: &str) -> Result<(), String> {
    let product = session_products()
        .iter()
        .find(|product| product.id == product_id)
        .ok_or("找不到已接入的会话客户端")?;
    if !product
        .variants
        .iter()
        .any(|variant| variant.id == variant_id && variant.engine.is_some())
    {
        return Err("该形态尚未接入 Linger 会话".into());
    }
    store.mutate_settings(|settings| {
        let defaults = settings.extra.entry(DEFAULTS).or_insert_with(|| json!({}));
        if !defaults.is_object() {
            *defaults = json!({});
        }
        defaults[product_id] = json!(variant_id);
    })
}

// The settings drawer can save a snapshot that predates a selection in the
// manager. Only the dedicated command owns this field.
pub(crate) fn preserve_defaults(incoming: &mut Settings, current: &Settings) {
    incoming.extra.remove(DEFAULTS);
    if let Some(defaults) = current.extra.get(DEFAULTS) {
        incoming.extra.insert(DEFAULTS.into(), defaults.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_default_uses_only_integrated_variants() {
        let mut settings = Settings::default();
        let mut products = session_products().iter();
        let chatgpt = products.find(|product| product.id == "chatgpt").unwrap();
        settings
            .extra
            .insert(DEFAULTS.into(), json!({"chatgpt":"codex-cli"}));
        assert_eq!(selected_variant(chatgpt, &settings).id, "chatgpt-desktop");
        let mut integrated = serde_json::from_value::<Product>(json!({
            "id":"example", "variants":[{"id":"one","name":"First","engine":"first","kind":"cli"},{"id":"two","name":"Second","engine":"second","kind":"desktop"}]
        })).unwrap();
        settings
            .extra
            .insert(DEFAULTS.into(), json!({"example":"two"}));
        assert_eq!(selected_variant(&integrated, &settings).id, "two");
        integrated.variants.last_mut().unwrap().engine = None;
        assert_eq!(selected_variant(&integrated, &settings).id, "one");
    }

    #[test]
    fn stale_settings_saves_keep_the_host_choice() {
        let mut current = Settings::default();
        let mut incoming = Settings::default();
        current
            .extra
            .insert(DEFAULTS.into(), json!({"kiro":"kiro-cli"}));
        incoming
            .extra
            .insert(DEFAULTS.into(), json!({"kiro":"kiro-desktop"}));
        preserve_defaults(&mut incoming, &current);
        assert_eq!(incoming.extra.get(DEFAULTS), current.extra.get(DEFAULTS));
    }

    #[test]
    fn published_defaults_survive_reopen_without_reclassifying_history() {
        let fixture = tempfile::tempdir().unwrap();
        let store = Store::load(fixture.path().to_owned());
        assert!(set_default(&store, "chatgpt", "codex-cli").is_err());
        set_default(&store, "kiro", "kiro-desktop").unwrap();
        store.op_update_settings(Settings::default()).unwrap();
        let reopened = Store::load(fixture.path().to_owned());
        assert_eq!(
            reopened.read(|d| d.settings.extra[DEFAULTS].clone()),
            json!({"kiro":"kiro-desktop"})
        );
        let clients = session_clients(&reopened);
        let chatgpt = clients
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "chatgpt")
            .unwrap();
        assert_eq!(chatgpt["engines"], json!(["chatgpt"]));
        let kiro = clients.as_array().unwrap().iter().find(|row| row["id"] == "kiro").unwrap();
        assert_eq!(kiro["engines"], json!(["kiro", "kiro-ide"]));
        assert_eq!(kiro["defaultEngine"], "kiro-ide");
        for (id, engine, label) in [
            ("kiro-older", "kiro", "Kiro CLI"),
            ("kiro-ide-sess_8ad261f8-3bdd-4f9d-8cfc-4e86e14f606f", "kiro-ide", "Kiro IDE"),
        ] {
            let session = serde_json::from_value(json!({"id":id,"title":"History","messages":[],"platform":engine})).unwrap();
            assert_eq!(session_form(&session).as_deref(), Some(label));
        }

        let mut old: crate::store::Session = serde_json::from_value(json!({
            "id":"chatgpt-external","title":"Existing conversation","messages":[],"platform":"chatgpt",
        })).unwrap();
        assert_eq!(session_form(&old), None);
        old.extra
            .insert("pageThreadId".into(), json!("saved-thread"));
        assert_eq!(session_form(&old).as_deref(), Some("ChatGPT 桌面版"));
    }
}
