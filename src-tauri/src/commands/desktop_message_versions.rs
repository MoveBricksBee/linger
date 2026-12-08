use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, Write};

use sha2::{Digest, Sha256};

use crate::store::Message;

struct Entry {
    message: Message,
    dispatch: Option<String>,
    autonomy: bool,
    display: Option<Message>,
    stamp: String,
    generation: u64,
}

/// Raw values and turn ownership invalidate the cached display and its version.
/// Store a second copy only for messages whose display differs from the source.
#[derive(Default)]
pub(super) struct MessageVersions {
    entries: HashMap<(String, String), Entry>,
    generation: u64,
    #[cfg(test)]
    pub(super) hashes: usize,
}

impl MessageVersions {
    pub(super) fn begin(&mut self) { self.generation = self.generation.wrapping_add(1); }

    pub(super) fn project<'a>(&'a mut self, session_id: &str, message: &'a Message, dispatch: Option<&str>, autonomy: bool) -> (&'a Message, &'a str) {
        #[cfg(test)]
        let hashes = &mut self.hashes;
        let project = || {
            let display = match message.display(dispatch, autonomy) {
                Cow::Owned(display) => Some(display),
                Cow::Borrowed(_) => None,
            };
            let stamp = version(display.as_ref().unwrap_or(message));
            #[cfg(test)]
            { *hashes += 1; }
            Entry {
                message: message.clone(), dispatch: dispatch.map(str::to_owned), autonomy, display,
                stamp, generation: self.generation,
            }
        };
        #[cfg(test)]
        let mut project = project;
        let entry = self.entries.entry((session_id.to_owned(), message.id.clone()))
            .and_modify(|entry| {
                if entry.dispatch.as_deref() != dispatch || entry.autonomy != autonomy || entry.message != *message {
                    *entry = project();
                }
            })
            .or_insert_with(project);
        entry.generation = self.generation;
        (entry.display.as_ref().unwrap_or(message), &entry.stamp)
    }

    pub(super) fn finish(&mut self) {
        self.entries.retain(|_, entry| entry.generation == self.generation);
    }
}

struct HashWriter<'a>(&'a mut Sha256);
impl Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

pub(super) fn version(message: &Message) -> String {
    let mut hash = Sha256::new();
    serde_json::to_writer(HashWriter(&mut hash), message).expect("serializable message");
    format!("{:x}", hash.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stamp(cache: &mut MessageVersions, session: &str, message: &Message) -> String {
        cache.project(session, message, None, false).1.to_owned()
    }

    #[test]
    fn exact_cache_detects_middle_edits_metadata_and_eviction() {
        let mut message: Message = serde_json::from_value(json!({
            "id":"m","role":"assistant","ts":1,"body":"a".repeat(2_000_000),
            "images":[{"url":"original"}]
        })).unwrap();
        let mut cache = MessageVersions::default();
        cache.begin();
        let first = stamp(&mut cache, "s", &message);
        for _ in 0..5 { assert_eq!(stamp(&mut cache, "s", &message), first); }
        assert_eq!(cache.hashes, 1);
        message.body.replace_range(1_234_567..1_234_568, "b");
        assert_ne!(stamp(&mut cache, "s", &message), first);
        assert_eq!(cache.hashes, 2);
        message.extra.insert("images".into(), json!([{"url":"edited"}]));
        let images = stamp(&mut cache, "s", &message);
        message.extra.insert("pinned".into(), json!(true));
        assert_ne!(stamp(&mut cache, "s", &message), images);
        message.ts += 1;
        stamp(&mut cache, "s", &message);
        message.role = "user".into();
        stamp(&mut cache, "s", &message);
        assert_eq!(cache.hashes, 6);
        stamp(&mut cache, "another-session", &message);
        assert_eq!(cache.entries.len(), 2);
        cache.finish();
        cache.begin();
        stamp(&mut cache, "s", &message);
        cache.finish();
        assert_eq!(cache.entries.len(), 1);
        cache.begin(); cache.finish();
        assert!(cache.entries.is_empty());
    }
}
