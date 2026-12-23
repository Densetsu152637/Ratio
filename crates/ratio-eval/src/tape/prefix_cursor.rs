//! Exact consumption of verified prefix lines during resume replay.

use std::collections::{BTreeMap, HashMap, btree_map::Entry};

use super::{Event, Loaded, Res, event_fields, json};

#[derive(Default)]
pub(super) struct PrefixCursor {
    pending: BTreeMap<usize, String>,
    lines: HashMap<String, usize>,
    events: HashMap<(&'static str, String), Vec<(usize, usize)>>,
    progress: HashMap<String, u64>,
    pending_paths: BTreeMap<String, usize>,
    pub(super) buffer: Vec<Event>,
    pub(super) frames: Vec<super::resume_runtime::ResumeFrame>,
    pub(super) started: Option<std::time::Instant>,
    pub(super) attempted: bool,
}

impl PrefixCursor {
    pub(super) fn new(text: &str, loaded: &Loaded) -> Self {
        let mut cursor = Self::default();
        let mut event_index = 0;
        for (line, raw) in text.lines().enumerate() {
            let Ok(value) = json::parse(raw) else {
                continue;
            };
            if let Some(event) = value.str("ev") {
                if let Some(ev) = loaded.events.get(event_index) {
                    if !matches!(ev, Event::Resume { .. }) {
                        let key = event_key(ev);
                        cursor
                            .events
                            .entry((ev.name(), key.to_owned()))
                            .or_default()
                            .push((line, event_index));
                        cursor.pending.insert(line, format!("{event} {key}"));
                        cursor.track_path(key);
                    }
                    event_index += 1;
                }
                continue;
            }
            for kind in ["e", "out", "blob"] {
                if let Some(key) = value.str(kind) {
                    let name = format!("{kind} {key}");
                    cursor.pending.insert(line, name.clone());
                    cursor.lines.insert(name, line);
                    if kind != "blob" {
                        cursor.track_path(key);
                    }
                    break;
                }
            }
        }
        // A streaming prefix may end after a blob but before its first reference.
        // Such a blob has no execution event and is already verified at load.
        let referenced: std::collections::HashSet<_> = loaded
            .entries
            .values()
            .filter_map(|entry| blob_for(&entry.res))
            .collect();
        for key in loaded
            .blobs
            .keys()
            .filter(|key| !referenced.contains(key.as_str()))
        {
            cursor.consume_line("blob", key);
        }
        cursor
    }

    pub(super) fn first_unreached(&self) -> Option<String> {
        self.pending.first_key_value().map(|(_, name)| name.clone())
    }

    pub(super) fn has_branch(&self, path: &str) -> bool {
        let path = path.replace('|', "/");
        if self.pending_paths.contains_key(&path) {
            return true;
        }
        let descendants = format!("{path}/");
        self.pending_paths
            .range(descendants.clone()..)
            .next()
            .is_some_and(|(key, _)| key.starts_with(&descendants))
    }

    pub(super) fn progress(&self, branch: &str) -> u64 {
        self.progress.get(branch).copied().unwrap_or_default()
    }

    pub(super) fn consume_entry(&mut self, loaded: &Loaded, key: &str) {
        if let Some(entry) = loaded.entries.get(key) {
            self.consume_line("e", key);
            if let Some(blob) = blob_for(&entry.res) {
                self.consume_line("blob", blob);
            }
        }
    }

    pub(super) fn consume_line(&mut self, kind: &str, key: &str) {
        if let Some(&line) = self.lines.get(&format!("{kind} {key}"))
            && self.pending.remove(&line).is_some()
            && kind != "blob"
        {
            self.advance(key);
        }
    }

    pub(super) fn consume_event(
        &mut self,
        loaded: &Loaded,
        kind: &'static str,
        key: &str,
        predicate: impl Fn(&Event) -> bool,
    ) -> bool {
        let Some(line) = self.events.get(&(kind, key.to_owned())).and_then(|items| {
            items.iter().find_map(|(line, index)| {
                (self.pending.contains_key(line) && predicate(&loaded.events[*index]))
                    .then_some(line)
            })
        }) else {
            return false;
        };
        self.pending.remove(line);
        self.advance(key);
        true
    }

    /// Records a freshly vouched approval, preserving its earlier audit marker if present.
    pub(super) fn record_honour(&mut self, loaded: &Loaded, key: String) {
        if self.sequence(loaded, "honoured", &key).is_some() {
            self.consume_event(loaded, "honoured", &key, |_| true);
        } else if !self.buffer.iter().any(|event| {
            matches!(event,
            Event::Honoured { key: buffered } if buffered == &key)
        }) {
            self.buffer.push(Event::Honoured { key });
        }
    }

    pub(super) fn consume_index(&mut self, kind: &'static str, key: &str, index: usize) {
        if let Some((line, _)) = self
            .events
            .get(&(kind, key.to_owned()))
            .and_then(|items| items.iter().find(|(_, found)| *found == index))
            && self.pending.remove(line).is_some()
        {
            self.advance(key);
        }
    }

    pub(super) fn sequence(&self, loaded: &Loaded, kind: &'static str, key: &str) -> Option<u64> {
        let &(_, index) = self.events.get(&(kind, key.to_owned()))?.first()?;
        loaded.event_sequences.get(index).copied()
    }

    fn track_path(&mut self, key: &str) {
        *self.pending_paths.entry(key.replace('|', "/")).or_default() += 1;
    }

    fn advance(&mut self, key: &str) {
        if let Entry::Occupied(mut path) = self.pending_paths.entry(key.replace('|', "/")) {
            if *path.get() == 1 {
                path.remove();
            } else {
                *path.get_mut() -= 1;
            }
        }
        *self
            .progress
            .entry(branch_for_key(key).into_owned())
            .or_default() += 1;
    }
}

pub(super) fn event_key(event: &Event) -> &str {
    event_fields(event).first().copied().unwrap_or_default()
}

fn blob_for(result: &Res) -> Option<&str> {
    match result {
        Res::Blob { name, .. } | Res::ErrorBlob { name, .. } => Some(name),
        _ => None,
    }
}

pub(super) fn branch_for_key(key: &str) -> std::borrow::Cow<'_, str> {
    let Some((path, site)) = key.rsplit_once('/') else {
        return key.into();
    };
    if !site.starts_with('e') || !site.contains('#') {
        return key.into();
    }
    let mut boundary = path.len();
    while let Some((parent, segment)) = path[..boundary].rsplit_once('/') {
        if segment.starts_with('c')
            && segment.split_once('#').is_some_and(|(_, tail)| {
                tail.contains(".b") || tail.strip_suffix(".fold").is_some()
            })
        {
            boundary = parent.len();
        } else {
            break;
        }
    }
    if boundary == path.len() {
        path.into()
    } else {
        format!("{}|{}", &path[..boundary], &path[boundary + 1..]).into()
    }
}
