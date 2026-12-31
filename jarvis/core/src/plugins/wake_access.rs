//! User-owned grants, kept outside plugin configuration. Both the word and the
//! recipient are pinned so an update cannot silently acquire a different phrase.
use super::{Host, Inner, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub phrase: String,
    pub stt: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub grant: Option<Grant>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub id: String,
    pub grant: Grant,
}

fn ready<'a>(g: &'a Inner, id: &str, grant: &Grant) -> Option<&'a Runtime> {
    let owner = g.plugins.get(id)?;
    let stt = g.plugins.get(&grant.stt)?;
    if grant.phrase.is_empty() || owner.manifest.wake_phrase != grant.phrase
        || !stt.manifest.provides("local_stt")
        || !stt.rt.as_ref()?.supports_stt()
        || !g.state.get(id)?.enabled || !g.state.get(&grant.stt)?.enabled
    {
        return None;
    }
    owner.rt.as_ref().filter(|rt| rt.running())
}

fn starts_with_phrase(text: &str, prefix: &str) -> bool {
    text.strip_prefix(prefix).is_some_and(|tail| tail.is_empty() || tail.starts_with(' '))
}

impl Host {
    pub(super) fn sync_wake_access(&self, g: &Inner) {
        let active = g.state.iter().any(|(id, state)| state.wake_access.as_ref()
            .is_some_and(|grant| ready(g, id, grant).is_some()));
        self.wake_access_active.store(active, Ordering::Release);
    }

    pub fn wake_choices(&self, available: impl Fn(&str) -> bool) -> Value {
        let g = self.inner.lock().unwrap();
        let mut owners = Vec::new();
        let mut recognizers = Vec::new();
        let mut commands = Vec::new();
        for (id, p) in &g.plugins {
            let grant = g.state.get(id).and_then(|s| s.wake_access.as_ref());
            let approved = g.state.get(id).map(|s| s.approved_prefixes.as_slice()).unwrap_or_default();
            if !p.manifest.command_prefixes.is_empty() || !approved.is_empty() {
                commands.push(json!({"id":id, "name":p.manifest.name, "prefixes":p.manifest.command_prefixes,
                    "approved":approved, "running":p.rt.as_ref().is_some_and(Runtime::running)}));
            }
            if !p.manifest.wake_phrase.is_empty() || grant.is_some() {
                owners.push(json!({"id":id, "name":p.manifest.name, "phrase":p.manifest.wake_phrase,
                    "available": available(&p.manifest.wake_phrase), "grant":grant, "ready":grant.is_some_and(|v| ready(&g, id, v).is_some()),
                    "running":p.rt.as_ref().is_some_and(Runtime::running)}));
            }
            if p.manifest.provides("local_stt") && p.rt.as_ref().is_some_and(Runtime::supports_stt) {
                recognizers.push(json!({"id":id, "name":p.manifest.name}));
            }
        }
        json!({"owners":owners, "recognizers":recognizers, "commands":commands})
    }

    pub fn set_wake_access(&self, id: &str, grant: Option<Grant>) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        if !g.plugins.contains_key(id) { return Err("Плагин удалён".into()); }
        if let Some(next) = &grant {
            if ready(&g, id, next).is_none() {
                return Err("Проверьте заявленную фразу и включите плагин и локальный распознаватель".into());
            }
            if g.state.iter().any(|(other, s)| other != id && s.wake_access.as_ref().is_some_and(|a| a.phrase == next.phrase)) {
                return Err("Эта фраза уже назначена другому плагину".into());
            }
        }
        let mut state = g.state.get(id).cloned().unwrap_or_default();
        state.wake_access = grant;
        self.save_voice_access(&mut g, id, state)
    }

    pub(super) fn save_voice_access(&self, g: &mut Inner, id: &str, updated: super::PluginState) -> Result<(), String> {
        let mut states = g.state.clone();
        states.insert(id.into(), updated);
        let bytes = serde_json::to_vec_pretty(&states).map_err(|e| e.to_string())?;
        crate::settings::write_atomic(&self.state_path(), &bytes, 0o600).map_err(|e| e.to_string())?;
        g.state = states;
        self.sync_wake_access(g);
        Ok(())
    }

    pub fn set_voice_prefixes(&self, id: &str, prefixes: Vec<String>) -> Result<(), String> {
        let mut g = self.inner.lock().unwrap();
        let plugin = g.plugins.get(id).ok_or("Плагин удалён")?;
        if !prefixes.is_empty() && (prefixes != plugin.manifest.command_prefixes
            || !plugin.rt.as_ref().is_some_and(Runtime::running)) {
            return Err("Проверьте список команд и включите плагин".into());
        }
        if g.state.iter().any(|(other, state)| other != id && state.approved_prefixes.iter().any(|existing|
            prefixes.iter().any(|p| starts_with_phrase(p, existing) || starts_with_phrase(existing, p)))) {
            return Err("Фраза пересекается с разрешением другого плагина".into());
        }
        let mut state = g.state.get(id).cloned().unwrap_or_default();
        state.approved_prefixes = prefixes;
        self.save_voice_access(&mut g, id, state)
    }

    /// Whether the transcript starts with an approved plugin prefix and its plugin is ready.
    /// Used before the model turn settles: a tool call must not bypass local plugin commands.
    pub fn has_voice_prefix(&self, text: &str) -> bool {
        let text = crate::fastcmd::strip_lead(&crate::fastcmd::norm_text(text));
        let g = self.inner.lock().unwrap();
        g.state.iter().any(|(id, state)| {
            if !state.enabled { return false; }
            let Some(p) = g.plugins.get(id) else { return false; };
            if !p.rt.as_ref().is_some_and(Runtime::running) { return false; }
            state.approved_prefixes.iter()
                .any(|s| p.manifest.command_prefixes.contains(s) && starts_with_phrase(&text, s))
        })
    }

    /// The caller already has a transcript. Do not start STT or forward the audio.
    pub async fn voice_prefix_command(&self, text: &str, profile: &str) -> Option<(String, String)> {
        let text = crate::fastcmd::strip_lead(&crate::fastcmd::norm_text(text));
        let (id, prefix, owner) = {
            let g = self.inner.lock().unwrap();
            g.state.iter().find_map(|(id, state)| {
                let p = g.plugins.get(id)?;
                let prefix = state.approved_prefixes.iter()
                    .filter(|s| p.manifest.command_prefixes.contains(s) && starts_with_phrase(&text, s))
                    .max_by_key(|s| s.len())?;
                if !state.enabled { return None; }
                Some((id.clone(), prefix.clone(), p.rt.as_ref().filter(|rt| rt.running())?.clone()))
            })?
        };
        let reply = owner.request("voice.command", json!({"source":"assistant","phrase":prefix,"text":text,"profile":profile}),
            std::time::Duration::from_secs(15)).await;
        match reply {
            Ok(v) if v["status"] == "declined" => None,
            Ok(v) if v["status"] == "handled" || v["status"] == "failed" =>
                Some((id, v["answer"].as_str().unwrap_or(if v["status"] == "handled" {"Выполнено"} else {"Команда не выполнена"})
                    .chars().take(250).collect())),
            _ => Some((id, "Плагин не подтвердил выполнение команды.".into())),
        }
    }

    pub(crate) fn wake_target(&self, phrase: &str) -> Option<Target> {
        let g = self.inner.lock().unwrap();
        g.state.iter().find_map(|(id, s)| {
            let grant = s.wake_access.as_ref()?;
            (grant.phrase == phrase && ready(&g, id, grant).is_some())
                .then(|| Target { id: id.clone(), grant: grant.clone() })
        })
    }

    pub(crate) fn wake_recipient(&self, target: &Target) -> Option<Runtime> {
        let g = self.inner.lock().unwrap();
        if g.state.get(&target.id)?.wake_access.as_ref()? != &target.grant { return None; }
        ready(&g, &target.id, &target.grant).cloned()
    }
}

#[cfg(all(test, feature = "lua"))]
mod tests {
    use super::*;
    use crate::plugins::Hooks;

    #[tokio::test]
    async fn two_owners_require_independent_grants_and_cannot_share_a_word() {
        let dir = std::env::temp_dir().join(format!("plugin-wakes-{}", crate::settings::rand_hex(8)));
        for (id, word) in [("lights", "домой"), ("music", "играй"), ("other", "домой")] {
            let path = dir.join("plugins").join(id);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("plugin.json"), json!({"id":id,"name":id,"kind":"lua","category":"fun",
                "main":"main.lua","wake_phrase":word,"command_prefixes":["включи песню"],"permissions":["commands"],"provides":["stt","local_stt"]}).to_string()).unwrap();
            std::fs::write(path.join("main.lua"), r#"return {
                transcribe=function(req) return {text="команда"} end,
                voice_command=function(req)
                    local reply = req.profile and (req.profile .. ":" .. req.text) or req.text
                    return {status="handled",answer=reply}
                end
            }"#).unwrap();
        }
        let host = Host::new(dir.clone(), Hooks::default());
        host.load().await;
        let home = Grant { phrase:"домой".into(), stt:"lights".into() };
        let play = Grant { phrase:"играй".into(), stt:"lights".into() };
        assert!(host.wake_target("домой").is_none());
        assert!(host.set_wake_access("lights", Some(play.clone())).is_err());
        host.set_wake_access("lights", Some(home.clone())).unwrap();
        assert!(host.set_wake_access("other", Some(home.clone())).is_err());
        host.set_wake_access("music", Some(play.clone())).unwrap();
        let music = host.wake_target("играй").unwrap();
        assert_eq!(music.id, "music");
        let rt = host.wake_recipient(&music).unwrap();
        let r = rt.request("voice.command", json!({"phrase":"играй","text":"трек"}), std::time::Duration::from_secs(2)).await.unwrap();
        assert_eq!(r["answer"], "трек");
        assert!(host.command("трек").await.is_none());
        let prefixes = vec!["включи песню".to_string()];
        assert!(host.voice_prefix_command("включи песню лето", "p2").await.is_none());
        host.set_voice_prefixes("music", prefixes.clone()).unwrap();
        assert!(host.set_voice_prefixes("other", prefixes).is_err());
        assert!(host.has_voice_prefix("включи песню Лето"));
        assert!(!host.has_voice_prefix("включи свет"));
        assert!(!host.has_voice_prefix("включи песнюшку"));
        let wake_named = crate::fastcmd::command_for_phrase("Жарвис, включи песню лето", "Джарвис");
        assert_eq!(wake_named, "джарвис включи песню лето");
        assert!(host.has_voice_prefix(&wake_named));
        assert_eq!(host.voice_prefix_command(&wake_named, "p2").await,
            Some(("music".into(), "p2:включи песню лето".into())));
        assert_eq!(host.voice_prefix_command("включи песню Лето", "p2").await,
            Some(("music".into(), "p2:включи песню лето".into())));
        assert_eq!(host.voice_prefix_command("включи песню Лето", "p1").await,
            Some(("music".into(), "p1:включи песню лето".into())));
        assert!(host.voice_prefix_command("включи свет", "p2").await.is_none());
        assert!(host.voice_prefix_command("включи песнюшку", "p2").await.is_none());
        host.set_voice_prefixes("music", Vec::new()).unwrap();
        assert!(!host.has_voice_prefix("включи песню лето"));
        assert!(host.voice_prefix_command("включи песню лето", "p2").await.is_none());
        host.set_wake_access("music", None).unwrap();
        assert!(host.wake_recipient(&music).is_none());
        assert!(host.wake_target("домой").is_some());
        host.set_wake_access("music", Some(play)).unwrap();
        host.set_enabled("lights", false).await.unwrap();
        assert!(host.wake_target("играй").is_none());
        host.set_enabled("lights", true).await.unwrap();
        assert!(host.wake_target("играй").is_some());
        host.uninstall("lights").await.unwrap();
        assert!(host.inner.lock().unwrap().state["music"].wake_access.is_none());
        host.uninstall("music").await.unwrap();
        host.uninstall("other").await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
