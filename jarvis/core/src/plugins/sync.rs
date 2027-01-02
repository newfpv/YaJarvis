//! Только проверенные настройки официальных плагинов. Никаких файлов,
//! хранилищ Lua, данных входа или прав в протоколе нет.
use super::*;
use std::io;

type Rows = BTreeMap<String, Value>;

fn invalid() -> io::Error {
    io::Error::other("Не удалось синхронизировать настройки плагина")
}

// Проверяем набор полей и тип с обеих сторон. Новый параметр манифеста
// сам по себе не даёт разрешения на передачу данных.
pub(crate) fn setting_kind(id: &str, key: &str) -> Option<&'static str> {
    match (id, key) {
        ("yandex-music", "quality" | "wave_diversity" | "wave_mood" | "wave_language")
        | ("currency", "bank") => Some("select"),
        ("weather", "fast") | ("youtube", "music_first") => Some("bool"),
        _ => None,
    }
}

fn portable(id: &str, field: &Setting) -> bool {
    !field.readonly
        && field.options_source.is_empty()
        && field.fields.is_empty()
        && setting_kind(id, &field.key) == Some(field.kind.as_str())
}

fn checked(field: &Setting, v: &Value) -> io::Result<Value> {
    if (field.kind == "select"
        && (field.options.is_empty() || v.as_str().is_none_or(|s| s.len() > 80)))
        || validate_setting_value(field, v, 0).map_err(|_| invalid())? != *v
    {
        return Err(invalid());
    }
    Ok(v.clone())
}

fn installed<'a>(inner: &'a Inner, id: &str, version: &str) -> io::Result<&'a Manifest> {
    let p = inner.plugins.get(id).ok_or_else(invalid)?;
    let m = &p.manifest;
    if !valid_id(id)
        || m.id != id
        || m.version != version
        || version.trim().is_empty()
        || version.eq_ignore_ascii_case("dev")
        || m.needs_newer_core()
        || p.err.starts_with("плагин повреждён")
        || inner.state.get(id).is_none_or(|s| s.removed || !s.official)
        || !m.settings.iter().any(|f| portable(id, f))
    {
        return Err(invalid());
    }
    Ok(m)
}

fn capture(m: &Manifest, settings: &Map<String, Value>) -> io::Result<Rows> {
    let mut rows = Rows::new();
    for field in m.settings.iter().filter(|f| portable(&m.id, f)) {
        if let Some(value) = settings.get(&field.key).filter(|v| !v.is_null()) {
            rows.insert(format!("setting/{}", field.key), checked(field, value)?);
        }
    }
    Ok(rows)
}

fn prepare(
    m: &Manifest,
    local: &Map<String, Value>,
    rows: &Rows,
) -> io::Result<Map<String, Value>> {
    let mut settings = local.clone();
    let mut count = 0;
    for field in m.settings.iter().filter(|f| portable(&m.id, f)) {
        if let Some(v) = rows.get(&format!("setting/{}", field.key)) {
            settings.insert(field.key.clone(), checked(field, v)?);
            count += 1;
        } else {
            settings.remove(&field.key);
        }
    }
    if rows.len() != count {
        return Err(invalid());
    }
    Ok(settings)
}

impl Host {
    pub(crate) fn sync_catalog(&self) -> BTreeMap<String, (String, String)> {
        let g = self.inner.lock().unwrap();
        g.plugins
            .iter()
            .filter_map(|(id, p)| {
                let m = installed(&g, id, &p.manifest.version).ok()?;
                Some((id.clone(), (m.name.clone(), m.version.clone())))
            })
            .collect()
    }

    pub(crate) fn sync_capture(&self, id: &str, version: &str) -> io::Result<Rows> {
        let _operation = self.install_lock.try_lock().map_err(|_| invalid())?;
        let g = self.inner.lock().unwrap();
        let m = installed(&g, id, version)?;
        capture(m, &g.state[id].settings)
    }

    fn sync_commit(&self, id: &str, version: &str, before: &Rows, next: &Rows) -> io::Result<()> {
        let mut g = self.inner.lock().unwrap();
        let m = installed(&g, id, version)?;
        let local = &g.state[id].settings;
        if capture(m, local)? != *before {
            return Err(invalid());
        }
        let update = prepare(m, local, next)?;
        if *local == update {
            return Ok(());
        }
        let old = std::mem::replace(&mut g.state_mut(id).settings, update);
        let result = serde_json::to_value(&g.state)
            .map_err(io::Error::other)
            .and_then(|v| {
                crate::secrets::write_encrypted(&self.data_dir, &self.state_path(), &v, false)
            });
        if let Err(e) = result {
            g.state_mut(id).settings = old;
            return Err(e);
        }
        // Как при сохранении через панель. Не прерываем музыку и не запускаем отключённый плагин.
        let rt = g.plugins[id].rt.clone();
        let settings = g.settings_of(id);
        if let Some(Runtime::Process(process)) = &rt {
            process.configure(settings);
            return Ok(());
        }
        drop(g);
        if let Some(rt) = rt {
            rt.configure(settings);
        }
        Ok(())
    }

    pub(crate) async fn sync_apply(
        self: &Arc<Self>,
        id: &str,
        version: &str,
        before: &Rows,
        next: &Rows,
    ) -> io::Result<()> {
        let host = self.clone();
        let (id, version, before, next) = (
            id.to_owned(),
            version.to_owned(),
            before.clone(),
            next.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let _operation = host.install_lock.try_lock().map_err(|_| invalid())?;
            host.sync_commit(&id, &version, &before, &next)
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sync_never_transfers_or_replaces_sessions_and_requires_official_origin() {
        let dir =
            std::env::temp_dir().join(format!("jarvis-sync-{}", crate::settings::rand_hex(8)));
        let host = Host::new(dir.clone(), Hooks::default());
        let id = "yandex-music";
        let plugin_dir = host.dir().join(id);
        std::fs::create_dir_all(plugin_dir.join("data")).unwrap();
        let session = plugin_dir.join("data/session.json");
        std::fs::write(&session, b"fixture").unwrap();
        let manifest: Manifest = serde_json::from_value(json!({
            "id":id,"name":"Demo","kind":"rust","version":"1.0",
            "settings":[{"key":"quality","type":"select","options":["normal","high"]},
                        {"key":"login","type":"text"},{"key":"auth","type":"password"},
                        {"key":"use_chatgpt","type":"bool"},{"key":"new_field","type":"text"}]
        }))
        .unwrap();
        {
            let mut g = host.inner.lock().unwrap();
            g.plugins.insert(
                id.into(),
                Plugin {
                    manifest,
                    dir: plugin_dir,
                    rt: None,
                    err: String::new(),
                },
            );
            g.state_mut(id).settings=json!({"quality":"normal","login":"local","auth":"fixture","use_chatgpt":false,"new_field":"local"}).as_object().unwrap().clone();
        }
        assert!(host.sync_capture(id, "1.0").is_err());
        host.inner.lock().unwrap().state_mut(id).official = true;
        let before = host.sync_capture(id, "1.0").unwrap();
        assert_eq!(
            before,
            Rows::from([("setting/quality".into(), json!("normal"))])
        );
        let next = Rows::from([("setting/quality".into(), json!("high"))]);
        for key in [
            "account",
            "setting/login",
            "setting/auth",
            "setting/use_chatgpt",
            "setting/new_field",
            "file/session.json",
        ] {
            let mut bad = next.clone();
            bad.insert(key.into(), json!(true));
            assert!(host.sync_apply(id, "1.0", &before, &bad).await.is_err());
            assert_eq!(host.sync_capture(id, "1.0").unwrap(), before);
        }
        assert!(
            host.sync_apply(
                id,
                "1.0",
                &before,
                &Rows::from([("setting/quality".into(), json!("other"))])
            )
            .await
            .is_err()
        );
        host.sync_apply(id, "1.0", &before, &next).await.unwrap();
        assert_eq!(host.sync_capture(id, "1.0").unwrap(), next);
        assert!(
            host.sync_apply(id, "1.0", &before, &Rows::new())
                .await
                .is_err()
        );
        host.sync_apply(id, "1.0", &next, &Rows::new())
            .await
            .unwrap();
        let settings = host.inner.lock().unwrap().state[id].settings.clone();
        assert_eq!(
            Value::Object(settings),
            json!({"login":"local","auth":"fixture","use_chatgpt":false,"new_field":"local"})
        );
        assert_eq!(std::fs::read(session).unwrap(), b"fixture");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
