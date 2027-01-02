//! Объявления Rust-плагинов живут только до закрытия их RPC-соединения.
use super::*;
use serde_json::{Value, json};

#[derive(PartialEq, Eq)]
pub(super) struct Service {
    owner: Arc<str>,
    pub(super) kind: String,
    pub(super) name: String,
    pub(super) port: u16,
    txt: Vec<u8>,
}

impl Service {
    pub(super) fn write_txt(&self, buf: &mut Vec<u8>, class: u16, ttl: u32) {
        encode_name(buf, &self.name);
        buf.extend_from_slice(&TYPE_TXT.to_be_bytes());
        buf.extend_from_slice(&class.to_be_bytes());
        buf.extend_from_slice(&ttl.to_be_bytes());
        buf.extend_from_slice(&(self.txt.len() as u16).to_be_bytes());
        buf.extend_from_slice(&self.txt);
    }

    fn announcement(&self, host: &str, ip: Ipv4Addr, ttl: u32) -> Vec<u8> {
        let mut packet = Packet::new(0);
        // Адрес общий с панелью. Только сам ответчик снимает его при смене сети или имени.
        if ttl != 0 {
            packet.answer(|b| push_rr_a(b, host, CLASS_CACHE_FLUSH, ttl, ip));
        }
        packet.answer(|b| push_rr_ptr(b, &self.kind, CLASS_IN, ttl, &self.name));
        packet.answer(|b| push_rr_srv(b, &self.name, CLASS_CACHE_FLUSH, ttl, self.port, host));
        packet.answer(|b| self.write_txt(b, CLASS_CACHE_FLUSH, ttl));
        packet.finish()
    }
}

fn service_names(params: &Value) -> Result<(&str, &str), String> {
    let service = params["service"].as_str().ok_or("Нужно поле service")?.trim();
    let instance = params["instance"].as_str().ok_or("Нужно поле instance")?.trim();
    let (label, proto) = service
        .strip_prefix('_')
        .and_then(|s| s.split_once("._"))
        .ok_or("service: ожидается _имя._tcp или _имя._udp")?;
    if !matches!(proto, "tcp" | "udp")
        || !(1..=32).contains(&label.len())
        || !label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || label.starts_with('-')
        || label.ends_with('-')
    {
        return Err("Некорректное имя сервиса".into());
    }
    if instance.is_empty()
        || instance.len() > 63
        || instance.contains('.')
        || !instance.bytes().all(|b| (0x20..=0x7e).contains(&b))
    {
        return Err("instance: 1–63 печатных ASCII-символа без точки".into());
    }
    // После автоматического переименования панель использует YaJarvis-<имя>.
    if service == "_http._tcp"
        && instance
            .split('-')
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case(INSTANCE_NAME))
    {
        return Err("Имя зарезервировано для веб-панели".into());
    }
    Ok((service, instance))
}

fn encode_txt(value: &Value) -> Result<Vec<u8>, String> {
    if value.is_null() {
        return Ok(vec![0]);
    }
    let entries = value.as_object().ok_or("txt: ожидается объект")?;
    if entries.len() > 32 {
        return Err("txt: не больше 32 ключей".into());
    }
    let mut keys = std::collections::BTreeSet::new();
    let mut data = Vec::new();
    for (key, value) in entries {
        if !(1..=64).contains(&key.len())
            || key.contains('=')
            || !key.bytes().all(|b| (0x20..=0x7e).contains(&b))
            || !keys.insert(key.to_ascii_lowercase())
        {
            return Err("txt: нужны разные ключи из 1–64 печатных ASCII-символов без '='".into());
        }
        let text = match value {
            Value::String(s) if s.len() <= 255 && !s.contains('\0') => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => u8::from(*b).to_string(),
            _ => return Err("txt: значения — строка до 255 байт без NUL, число или bool".into()),
        };
        let len =
            u8::try_from(key.len() + 1 + text.len()).map_err(|_| "txt: строка key=value до 255 байт")?;
        data.push(len);
        data.extend_from_slice(key.as_bytes());
        data.push(b'=');
        data.extend_from_slice(text.as_bytes());
        if data.len() > 1200 {
            return Err("txt: максимум 1200 байт".into());
        }
    }
    if data.is_empty() {
        data.push(0);
    }
    Ok(data)
}

// Каждое соединение получает отдельный Arc, даже при перезапуске того же плагина.
// Содержимое даёт общий лимит на плагин, идентичность Arc определяет владельца.
pub(crate) struct Registration {
    mdns: Arc<MdnsResponder>,
    owner: Arc<str>,
}

impl MdnsResponder {
    pub(crate) fn registration(self: &Arc<Self>, m: &crate::plugins::Manifest) -> Option<Arc<Registration>> {
        (m.kind == "rust" && m.api == 2 && m.permissions.iter().any(|p| p == "system.mdns")).then(|| {
            Arc::new(Registration {
                mdns: self.clone(),
                owner: Arc::from(m.id.as_str()),
            })
        })
    }

    pub(super) fn snapshot(&self) -> Services {
        self.services.read().unwrap().clone()
    }

    #[cfg(test)]
    pub(crate) fn service_count(&self) -> usize {
        self.snapshot().len()
    }
}

pub(super) type Services = Arc<Vec<Arc<Service>>>;

impl Registration {
    pub(crate) fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        let (service, instance) = service_names(params)?;
        let kind = format!("{service}.local");
        let name = format!("{instance}.{kind}");
        let mut services = self.mdns.services.write().unwrap();
        let pos = services.iter().position(|s| s.name.eq_ignore_ascii_case(&name));
        if let Some(i) = pos
            && !Arc::ptr_eq(&services[i].owner, &self.owner)
        {
            return Err("Имя занято другим процессом".into());
        }
        if method == "mdns.withdraw" {
            if let Some(i) = pos {
                Arc::make_mut(&mut services).remove(i);
                self.mdns.services_changed.notify_one();
            }
            return Ok(json!({"ok":true,"withdrawn":pos.is_some()}));
        }
        if method != "mdns.advertise" {
            return Err("Неизвестный метод mDNS".into());
        }
        if pos.is_none()
            && (services.len() >= 32 || services.iter().filter(|s| s.owner == self.owner).count() >= 16)
        {
            return Err("Лимит mDNS-сервисов: 16 на плагин, 32 на колонку".into());
        }
        if !params["host"].is_null() {
            let host = params["host"].as_str().ok_or("host: ожидается имя колонки")?;
            let raw = host.trim().trim_end_matches('.').to_ascii_lowercase();
            let label = raw.strip_suffix(".local").unwrap_or(&raw);
            if format!("{label}.local") != self.mdns.active_domain() {
                return Err("Публиковать сервис можно только от имени колонки".into());
            }
        }
        let port = params["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p > 0)
            .ok_or("port: число 1..65535")?;
        let entry = Arc::new(Service {
            owner: self.owner.clone(),
            kind,
            name,
            port,
            txt: encode_txt(&params["txt"])?,
        });
        let reply = json!({"ok":true,"service":service,"instance":instance,"port":port});
        if let Some(i) = pos {
            if services[i] == entry {
                return Ok(reply);
            }
            Arc::make_mut(&mut services)[i] = entry;
        } else {
            Arc::make_mut(&mut services).push(entry);
        }
        self.mdns.services_changed.notify_one();
        Ok(reply)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut services = self.mdns.services.write().unwrap();
        if services.iter().any(|s| Arc::ptr_eq(&s.owner, &self.owner)) {
            Arc::make_mut(&mut services).retain(|s| !Arc::ptr_eq(&s.owner, &self.owner));
            self.mdns.services_changed.notify_one();
        }
    }
}

// При обновлении порта или TXT достаточно нового анонса с cache-flush.
// Прощание снимает только действительно исчезнувшие имена.
pub(super) async fn announce_changes(
    sock: &UdpSocket,
    host: &str,
    ip: Ipv4Addr,
    previous: &Services,
    current: &Services,
    refresh: bool,
) {
    let mcast = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
    for old in previous.iter() {
        if !current.iter().any(|s| s.name.eq_ignore_ascii_case(&old.name)) {
            let _ = sock.send_to(&old.announcement(host, ip, 0), mcast).await;
        }
    }
    for svc in current.iter() {
        if refresh || !previous.contains(svc) {
            let _ = sock
                .send_to(&svc.announcement(host, ip, TTL_DEFAULT), mcast)
                .await;
        }
    }
}

#[cfg(test)]
mod tests;
