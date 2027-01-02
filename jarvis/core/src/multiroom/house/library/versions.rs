//! Один индекс на локальную категорию, общий для всех её соседей.
//! Состояние удалённой колонки не хранится: решение конфликта привязано
//! к обеим версиям и применяется только после повторного обмена.
use super::{replica::fingerprint, *};
use std::path::PathBuf;

pub(super) type Values = BTreeMap<String, Value>;
type Clock = BTreeMap<String, u64>;
type Index = BTreeMap<String, Row<String>>;
pub(super) type Rows = BTreeMap<String, Row<Value>>;
const MAX_ROWS: usize = 8192;
pub(super) const MAX_FRAME: usize = 2 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Row<T> {
    v: Clock,
    value: Option<T>,
}

#[derive(Clone, Serialize)]
pub(super) struct Conflict {
    kind: &'static str,
    plugin: String,
    label: String,
    pub token: String,
    #[serde(skip)]
    pub remote: Option<bool>,
    #[serde(skip)]
    signature: String,
}

fn dominates(a: &Clock, b: &Clock) -> bool {
    b.iter().all(|(id, n)| a.get(id).is_some_and(|m| m >= n))
}

fn advance(clock: &mut Clock, me: &str) -> io::Result<()> {
    let n = clock.entry(me.into()).or_default();
    *n = n.checked_add(1).ok_or_else(invalid)?;
    Ok(())
}

pub(super) fn live(rows: &Rows) -> Values {
    rows.iter()
        .filter_map(|(k, r)| Some((k.clone(), r.value.clone()?)))
        .collect()
}

fn mark(v: &Value) -> io::Result<String> {
    if v.is_null() {
        return Err(invalid());
    }
    Ok(fingerprint(&serde_json::to_vec(v)?))
}

fn validate(rows: &Rows) -> io::Result<()> {
    if rows.len() > MAX_ROWS
        || rows.values().any(|r| {
            r.v.is_empty()
                || r.v.len() > 64
                || r.v.iter().any(|(id, n)| {
                    *n == 0
                        || *n == u64::MAX
                        || id.len() != 32
                        || !id.bytes().all(|b| b.is_ascii_hexdigit())
                })
        })
    {
        return Err(invalid());
    }
    if serde_json::to_vec(rows)?.len() > MAX_FRAME {
        return Err(invalid());
    }
    Ok(())
}

pub(super) struct Journal {
    path: PathBuf,
    index: Index,
}

impl Journal {
    pub fn open(dir: &std::path::Path, namespace: &str) -> io::Result<Self> {
        let dir = dir.join("speaker-sync");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("v2-{}.json", fingerprint(namespace.as_bytes())));
        let index = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Index::new(),
            Err(e) => return Err(e),
        };
        Ok(Self { path, index })
    }

    /// Отсутствие выключенной категории не является удалением.
    pub fn observe(
        &mut self,
        me: &str,
        mut data: Values,
        allowed: impl Fn(&str) -> bool,
    ) -> io::Result<Rows> {
        let mut rows = Rows::new();
        for (k, r) in &self.index {
            if !allowed(k) {
                continue;
            }
            let value = data.remove(k);
            let mut v = r.v.clone();
            if value.as_ref().map(mark).transpose()? != r.value {
                advance(&mut v, me)?;
            }
            rows.insert(k.clone(), Row { v, value });
        }
        for (k, value) in data {
            if !allowed(&k) {
                return Err(invalid());
            }
            rows.insert(
                k,
                Row {
                    v: Clock::from([(me.into(), 1)]),
                    value: Some(value),
                },
            );
        }
        validate(&rows)?;
        self.save(&rows)?;
        Ok(rows)
    }

    pub fn save(&mut self, rows: &Rows) -> io::Result<()> {
        let mut changed = false;
        for (k, row) in rows {
            let item = Row {
                v: row.v.clone(),
                value: row.value.as_ref().map(mark).transpose()?,
            };
            if self.index.get(k) != Some(&item) {
                self.index.insert(k.clone(), item);
                changed = true;
            }
        }
        if self.index.len() > MAX_ROWS {
            return Err(invalid());
        }
        if changed {
            crate::settings::write_atomic(&self.path, &serde_json::to_vec(&self.index)?, 0o600)?;
        }
        Ok(())
    }
}

/// Счётчики относятся к станции, а не к паре. Поэтому правка, пришедшая
/// через третью колонку, не становится новой локальной правкой.
pub(super) fn merge(
    me: &str,
    namespace: &str,
    local: &Rows,
    remote: Rows,
    previous: &[Conflict],
    pending: &mut Vec<Conflict>,
) -> io::Result<Rows> {
    validate(&remote)?;
    let mut next = local.clone();
    let plugin = namespace.strip_prefix("plugin/");
    let people = namespace == "people";
    for (k, other) in remote {
        let Some(row) = next.get_mut(&k) else {
            next.insert(k, other);
            continue;
        };
        let here = dominates(&row.v, &other.v);
        let there = dominates(&other.v, &row.v);
        let mut resolved = false;
        if there && !here {
            row.value = other.value;
        } else if here == there && row.value != other.value {
            if (people || plugin.is_some())
                && (plugin.is_some() || row.value.is_some() && other.value.is_some())
            {
                let signature = fingerprint(&serde_json::to_vec(&(namespace, &k, &row, &other))?);
                let old = previous.iter().find(|c| c.signature == signature);
                if let Some(take_remote) = old.and_then(|c| c.remote) {
                    if take_remote {
                        row.value = other.value;
                    }
                    resolved = true;
                } else {
                    if pending.len() >= 128 {
                        return Err(invalid());
                    }
                    let label = if people {
                        format!(
                            "Карточка человека {}",
                            k.split('/').nth(1).unwrap_or_default()
                        )
                    } else {
                        format!("Настройка {}", k.trim_start_matches("setting/"))
                    };
                    pending.push(Conflict {
                        kind: if people { "people" } else { "plugin" },
                        plugin: plugin.unwrap_or_default().into(),
                        label,
                        token: match old {
                            Some(c) => c.token.clone(),
                            None => hex::encode(random()?),
                        },
                        remote: None,
                        signature,
                    });
                    continue;
                }
            } else if other.value.is_none()
                || row.value.is_some()
                    && serde_json::to_vec(&other.value)? < serde_json::to_vec(&row.value)?
            {
                row.value = other.value;
            }
        }
        for (id, n) in other.v {
            let slot = row.v.entry(id).or_default();
            *slot = (*slot).max(n);
        }
        if resolved {
            advance(&mut row.v, me)?;
        }
    }
    if people {
        let deleted: BTreeSet<_> = next
            .iter()
            .filter(|(_, r)| r.value.is_none())
            .filter_map(|(k, _)| k.strip_prefix("person/").map(str::to_owned))
            .collect();
        for (k, r) in &mut next {
            if (k.starts_with("voice/") || k.starts_with("fact/"))
                && r.value.is_some()
                && k.split('/').nth(1).is_some_and(|id| deleted.contains(id))
            {
                r.value = None;
                advance(&mut r.v, me)?;
            }
        }
    }
    validate(&next)?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(node: &str, value: Option<Value>) -> Row<Value> {
        Row {
            v: BTreeMap::from([(node.to_owned(), 1)]),
            value,
        }
    }

    #[test]
    fn concurrent_card_changes_need_a_repeatable_choice() {
        let me = "c".repeat(32);
        let local = BTreeMap::from([("person/a".into(), row(&"a".repeat(32), Some(json!([1]))))]);
        let remote = BTreeMap::from([("person/a".into(), row(&"b".repeat(32), Some(json!([2]))))]);
        let mut pending = Vec::new();
        let merged = merge(&me, "people", &local, remote.clone(), &[], &mut pending).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].label, "Карточка человека a");
        assert_eq!(merged["person/a"].value, Some(json!([1])));

        let mut choice = pending.clone();
        choice[0].remote = Some(true);
        let mut none = Vec::new();
        let resolved = merge(&me, "people", &local, remote, &choice, &mut none).unwrap();
        assert!(none.is_empty());
        assert_eq!(resolved["person/a"].value, Some(json!([2])));
        assert_eq!(resolved["person/a"].v.get(&me), Some(&1));
    }

    #[test]
    fn deleting_a_person_also_tombstones_their_voice_and_facts() {
        let me = "a".repeat(32);
        let peer = "b".repeat(32);
        let local = BTreeMap::from([
            ("person/x".into(), row(&me, Some(json!({"name":"Аня"})))),
            ("voice/x/s".into(), row(&me, Some(json!([1, 2])))),
            ("fact/x/f".into(), row(&me, Some(json!("- чай")))),
        ]);
        let remote = BTreeMap::from([("person/x".into(), row(&peer, None))]);
        let mut pending = Vec::new();
        let next = merge(&me, "people", &local, remote, &[], &mut pending).unwrap();
        assert_eq!(next["person/x"].value, None);
        assert_eq!(next["voice/x/s"].value, None);
        assert_eq!(next["fact/x/f"].value, None);
    }
}
