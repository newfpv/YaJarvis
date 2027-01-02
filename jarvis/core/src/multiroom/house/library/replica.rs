//! Two-party merge. We store revision counters and fingerprints, never a second
//! copy of a dossier or a deleted character. No dependence on station clocks.
use super::{Flags, Share};
use crate::{
    memory::{Memory, profile_lines},
    settings::{Prompt, Settings, Store, rand_hex, write_atomic},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) const MAX_BYTES: usize = 1024 * 1024;
const MAX_RECORDS: usize = 8192;

fn invalid() -> io::Error {
    io::Error::other("invalid speaker library")
}

pub(super) fn fingerprint(bytes: &[u8]) -> String {
    hex::encode(&Sha256::digest(bytes)[..16])
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Record<T> {
    // Smaller speaker id owns slot 0, larger id owns slot 1.
    v: [u64; 2],
    // A deletion must outlive a disconnected peer.
    value: Option<T>,
}

type Rows<T> = BTreeMap<String, Record<T>>;
type Index = Rows<String>;

fn mark<T: Serialize>(value: &T) -> io::Result<String> {
    Ok(fingerprint(&serde_json::to_vec(value)?))
}

fn index<T: Serialize>(rows: &Rows<T>) -> io::Result<Index> {
    rows.iter()
        .map(|(key, row)| {
            let value = row.value.as_ref().map(mark).transpose()?;
            Ok((key.clone(), Record { v: row.v, value }))
        })
        .collect()
}

fn persist(path: &Path, versions: &Index) -> io::Result<()> {
    if versions.len() > MAX_RECORDS {
        return Err(invalid());
    }
    fs::create_dir_all(path.parent().ok_or_else(invalid)?)?;
    write_atomic(path, &serde_json::to_vec(versions)?, 0o600)
}

fn observe<T: Serialize>(
    path: &Path,
    side: usize,
    mut current: BTreeMap<String, T>,
) -> io::Result<Rows<T>> {
    let saved: Index = match fs::read(path) {
        Ok(b) => serde_json::from_slice(&b)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Index::new(),
        Err(e) => return Err(e),
    };
    let mut rows = Rows::new();
    for (key, old) in &saved {
        let value = current.remove(key);
        let mut v = old.v;
        if value.as_ref().map(mark).transpose()? != old.value {
            v[side] = v[side].checked_add(1).ok_or_else(invalid)?;
        }
        rows.insert(key.clone(), Record { v, value });
    }
    for (key, value) in current {
        let mut v = [0; 2];
        v[side] = 1;
        rows.insert(key, Record { v, value: Some(value) });
    }
    let next = index(&rows)?;
    // Record local observations before the first byte leaves. If the connection
    // drops after sending, a subsequent deletion still produces a tombstone.
    if next != saved {
        persist(path, &next)?;
    }
    Ok(rows)
}

fn merge<T: Clone + Ord>(here: &Rows<T>, there: Rows<T>) -> Rows<T> {
    let mut merged = here.clone();
    for (key, other) in there {
        let Some(local) = merged.get_mut(&key) else {
            merged.insert(key, other);
            continue;
        };
        let [a, b] = local.v;
        let [c, d] = other.v;
        let newer = c >= a && d >= b && (c > a || d > b);
        let concurrent = !(a >= c && b >= d) && !newer;
        // A concurrent deletion wins. For competing edits pick the same
        // content on both speakers and acknowledge both versions.
        if newer || ((concurrent || local.v == other.v) && other.value < local.value) {
            local.value = other.value;
        }
        local.v = [a.max(c), b.max(d)];
    }
    merged
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Character {
    name: String,
    text: String,
}

fn custom(id: &str) -> bool {
    id.len() == 9 && id.starts_with('c') && id[1..].bytes().all(|c| c.is_ascii_hexdigit())
}

fn characters(s: &Settings) -> BTreeMap<String, Character> {
    s.prompts
        .iter()
        .filter(|p| custom(&p.id))
        .map(|p| (p.id.clone(), Character { name: p.name.clone(), text: p.text.clone() }))
        .collect()
}

/// `people` — характеры, выбранные у людей этой колонки. Возвращает пары «прежний id → новый»
/// для характеров, которые остались у нас личной копией: по ним нужно поправить выбор у людей.
fn apply_characters(
    s: &mut Settings,
    mut new: BTreeMap<String, Character>,
    people: &BTreeSet<String>,
) -> Vec<(String, String)> {
    let mut renamed = Vec::new();
    s.prompts.retain_mut(|p| {
        if !custom(&p.id) {
            return true;
        }
        if let Some(c) = new.remove(&p.id) {
            p.name = c.name;
            p.text = c.text;
            return true;
        }
        if !s.profiles.iter().any(|a| a.prompt == p.id) && !people.contains(&p.id) {
            return false;
        }
        // A peer may remove a library item, but cannot change our assistant's
        // or person's choice. Preserve its exact text as a private, non-exportable copy.
        let local = format!("local-{}", rand_hex(8));
        for profile in s.profiles.iter_mut().filter(|a| a.prompt == p.id) {
            profile.prompt.clone_from(&local);
        }
        renamed.push((std::mem::replace(&mut p.id, local.clone()), local));
        true
    });
    s.prompts.extend(new.into_iter().map(|(id, c)| Prompt { id, name: c.name, text: c.text }));
    renamed
}

fn live<T: Clone>(rows: &Rows<T>) -> BTreeMap<String, T> {
    rows.iter()
        .filter_map(|(id, row)| Some((id.clone(), row.value.clone()?)))
        .collect()
}

// The memory editor presents one fact per line. A rewrite removes the old
// line and adds its replacement. Two independent rewrites retain both new
// formulations instead of dropping one silently.
fn facts(source: &str) -> BTreeMap<String, String> {
    source.lines().map(|s| (fingerprint(s.as_bytes()), s.to_owned())).collect()
}

pub(super) fn ordered(source: &str, mut next: BTreeMap<String, String>) -> String {
    let mut lines: Vec<_> = source
        .lines()
        .filter_map(|s| next.remove(&fingerprint(s.as_bytes())))
        .collect();
    lines.extend(next.into_values());
    lines.join("\n")
}

#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Data {
    facts: Rows<String>,
    characters: Rows<Character>,
}

impl Data {
    fn validate(&self, allow: Flags) -> io::Result<()> {
        if (!allow.facts && !self.facts.is_empty())
            || (!allow.characters && !self.characters.is_empty())
            || self.facts.len() > MAX_RECORDS || self.characters.len() > MAX_RECORDS
        {
            return Err(invalid());
        }
        for (key, item) in &self.facts {
            if key.len() != 32 || !key.bytes().all(|c| c.is_ascii_hexdigit())
                || item.value.as_ref().is_some_and(|s| {
                    s.is_empty() || s.contains(['\r', '\n']) || s.chars().count() > 20000
                        || profile_lines(s) != *s || fingerprint(s.as_bytes()) != *key
                })
            {
                return Err(invalid());
            }
        }
        for (key, item) in &self.characters {
            if !custom(key) || item.value.as_ref().is_some_and(|c| {
                c.name.trim().is_empty() || c.name.chars().count() > 80
                    || c.text.trim().is_empty() || c.text.len() > 20000
            }) {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Replica {
    pub store: Store,
    pub people: Arc<crate::bio::BioStore>,
    pub memory: Option<Arc<Memory>>,
    pub dir: PathBuf,
    pub side: usize,
    pub share: Share,
}

impl Replica {
    fn path(&self, kind: &str) -> PathBuf {
        let scope = if kind == "facts" { self.share.scope.as_deref().unwrap_or("") } else { "" };
        let key = format!("{}:{kind}:{scope}", self.share.peer.id);
        self.dir.join("speaker-sync").join(format!("{}.json", fingerprint(key.as_bytes())))
    }

    fn memory(&self) -> io::Result<Arc<Memory>> {
        let scope = self.share.scope.as_deref().ok_or_else(invalid)?;
        Ok(self.memory.as_ref().ok_or_else(invalid)?.scoped((!scope.is_empty()).then_some(scope)))
    }

    pub fn allowed(&self) -> Flags {
        let mut flags = self.share.allowed(&self.store);
        flags.facts &= self.memory.is_some();
        flags
    }

    pub fn capture(&self, allow: Flags) -> io::Result<Data> {
        if self.allowed().intersection(allow) != allow {
            return Err(invalid());
        }
        let mut data = Data::default();
        if allow.facts {
            let source = self.memory()?.facts();
            data.facts = observe(&self.path("facts"), self.side, facts(&source))?;
        }
        if allow.characters {
            data.characters = observe(&self.path("characters"), self.side, self.store.with(characters))?;
        }
        data.validate(allow)?;
        Ok(data)
    }

    pub fn apply(&self, allow: Flags, local: Data, remote: Data) -> io::Result<()> {
        if self.allowed().intersection(allow) != allow {
            return Err(invalid());
        }
        remote.validate(allow)?;
        let merged = Data {
            facts: merge(&local.facts, remote.facts),
            characters: merge(&local.characters, remote.characters),
        };
        self.commit(allow, local, merged, true)
    }

    fn commit(&self, allow: Flags, local: Data, merged: Data, pair: bool) -> io::Result<()> {
        if serde_json::to_vec(&merged)?.len() > MAX_BYTES {
            return Err(invalid());
        }
        merged.validate(allow)?;
        if local.facts != merged.facts {
            let memory = self.memory()?;
            let source = memory.facts();
            // Optimistic commit: if the user or the summarizer touched the
            // dossier in flight, retry against that new base on the next pass.
            if facts(&source) != live(&local.facts) {
                return Err(invalid());
            }
            let next = ordered(&source, live(&merged.facts));
            if next != source {
                memory.copy_profile(Some(&source), &next).map_err(|_| invalid())?;
            }
            if pair {
                persist(&self.path("facts"), &index(&merged.facts)?)?;
            }
        }
        if local.characters != merged.characters {
            let before = live(&local.characters);
            let next = live(&merged.characters);
            if before != next {
                // Снимок берём до замка настроек: голоса и настройки нигде не запираются вместе.
                let people = self.people.characters();
                let mut renamed = Vec::new();
                self.store.update(|s| -> io::Result<()> {
                    if characters(s) != before {
                        return Err(invalid());
                    }
                    renamed = apply_characters(s, next, &people);
                    Ok(())
                })?;
                for (old, new) in renamed {
                    if let Err(e) = self.people.rename_character(&old, &new) {
                        log::warn!("дом: характер у человека не перенесён на личную копию: {e}");
                    }
                }
            }
            if pair {
                persist(&self.path("characters"), &index(&merged.characters)?)?;
            }
        }
        Ok(())
    }

    // V2 использует те же правила проверки и записи. Версии хранятся
    // отдельно для всей группы, V1 сохраняет старый индекс каждой пары.
    pub fn values(&self, flags: Flags) -> io::Result<super::versions::Values> {
        if self.allowed().intersection(flags) != flags {
            return Err(invalid());
        }
        if flags.facts {
            Ok(facts(&self.memory()?.facts())
                .into_iter()
                .map(|(key, line)| (key, serde_json::Value::String(line)))
                .collect())
        } else {
            self.store
                .with(characters)
                .into_iter()
                .map(|(key, c)| Ok((key, serde_json::to_value(c)?)))
                .collect()
        }
    }

    pub fn commit_values(
        &self,
        flags: Flags,
        before: super::versions::Values,
        next: super::versions::Values,
    ) -> io::Result<()> {
        if self.allowed().intersection(flags) != flags {
            return Err(invalid());
        }
        let decode = |rows: super::versions::Values| -> io::Result<Data> {
            let mut data = Data::default();
            for (key, value) in rows {
                if flags.facts {
                    data.facts.insert(
                        key,
                        Record {
                            v: [0; 2],
                            value: Some(serde_json::from_value(value)?),
                        },
                    );
                } else {
                    data.characters.insert(
                        key,
                        Record {
                            v: [0; 2],
                            value: Some(serde_json::from_value(value)?),
                        },
                    );
                }
            }
            Ok(data)
        };
        self.commit(flags, decode(before)?, decode(next)?, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_chosen_for_a_person_survives_removal_from_the_house_library() {
        let mut s = Settings::default();
        s.prompts = vec![
            Prompt { id: "c1a2b3c4d".into(), name: "Сказочник".into(), text: "Говори сказками".into() },
            Prompt { id: "c00000001".into(), name: "Лишний".into(), text: "x".into() },
            Prompt { id: "jarvis".into(), name: "Джарвис".into(), text: "y".into() },
        ];
        let people: BTreeSet<String> = ["c1a2b3c4d".to_string()].into();
        // На другой колонке дома оба общих характера удалили.
        let renamed = apply_characters(&mut s, BTreeMap::new(), &people);
        assert_eq!(renamed.len(), 1);
        let (old, new) = &renamed[0];
        assert!(old == "c1a2b3c4d" && new.starts_with("local-"), "{old} → {new}");
        assert!(s.prompts.iter().any(|p| &p.id == new && p.text == "Говори сказками"), "текст остался личной копией");
        assert!(!s.prompts.iter().any(|p| p.id == "c00000001" || p.id == "c1a2b3c4d"));
        assert!(s.prompts.iter().any(|p| p.id == "jarvis"), "встроенный характер не трогаем");
        assert!(characters(&s).is_empty(), "личная копия в дом не уходит");
        // Без выбора у людей характер удаляется, как и раньше.
        let mut s = Settings::default();
        s.prompts = vec![Prompt { id: "c1a2b3c4d".into(), name: "Сказочник".into(), text: "t".into() }];
        s.profiles.iter_mut().for_each(|a| a.prompt = "jarvis".into());
        assert!(apply_characters(&mut s, BTreeMap::new(), &BTreeSet::new()).is_empty());
        assert!(s.prompts.is_empty());
    }
}
