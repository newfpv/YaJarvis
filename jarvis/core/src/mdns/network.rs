//! Один снимок адреса для mDNS, net.status и net.changed.
use super::*;
use serde_json::{Value, json};

#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct Network {
    pub(super) ip: Option<Ipv4Addr>,
    iface: Option<String>,
    prefix: Option<u8>,
}

impl Network {
    fn status(&self) -> Value {
        let subnet = self.ip.zip(self.prefix).map(|(ip, bits)| {
            let mask = u32::MAX.checked_shl(32 - u32::from(bits)).unwrap_or(0);
            format!("{}/{bits}", Ipv4Addr::from(u32::from(ip) & mask))
        });
        json!({"iface":self.iface,"ipv4":self.ip,"subnet":subnet})
    }
}

impl MdnsResponder {
    pub(crate) async fn for_plugins(store: Store) -> Arc<Self> {
        let mdns = Self::new(store);
        let initial = tokio::task::spawn_blocking(current_network)
            .await
            .unwrap_or_default();
        *mdns.network.write().unwrap() = initial;
        mdns
    }

    pub(crate) fn net_status(&self) -> Value {
        self.network.read().unwrap().status()
    }

    pub(super) fn set_network(&self, next: Network) -> Option<Value> {
        let mut current = self.network.write().unwrap();
        if *current == next {
            return None;
        }
        *current = next;
        Some(current.status())
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_interface(output: &str, iface: &str) -> Option<Network> {
    output.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        fields.next()?;
        let name = fields.next()?.trim_end_matches(':').split('@').next()?;
        if name != iface {
            return None;
        }
        fields.find(|f| *f == "inet")?;
        let (addr, prefix) = fields.next()?.split_once('/')?;
        let ip = crate::wifi::parse_usable_sta_ipv4(addr)?;
        let prefix = prefix.parse::<u8>().ok().filter(|n| *n <= 32)?;
        Some(Network {
            ip: Some(ip),
            iface: Some(iface.to_owned()),
            prefix: Some(prefix),
        })
    })
}

#[cfg(target_os = "linux")]
pub(super) fn current_network() -> Network {
    let bin = if std::path::Path::new("/sbin/ip").exists() {
        "/sbin/ip"
    } else {
        "ip"
    };
    let Ok(out) = std::process::Command::new(bin)
        .args(["-4", "-o", "addr", "show"])
        .output()
    else {
        return Network::default();
    };
    if !out.status.success() {
        return Network::default();
    }
    let output = String::from_utf8_lossy(&out.stdout);
    // В списке могут быть также loopback, VPN и виртуальные мосты.
    if let Some(wifi) = parse_interface(&output, "wlan0") {
        return wifi;
    }
    output
        .lines()
        .find_map(|line| {
            let iface = line
                .split_whitespace()
                .nth(1)?
                .trim_end_matches(':')
                .split('@')
                .next()?;
            if !iface.starts_with("eth") && !iface.starts_with("en") {
                return None;
            }
            parse_interface(line, iface)
        })
        .unwrap_or_default()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn current_network() -> Network {
    Network {
        ip: current_lan_ipv4(),
        ..Network::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_belongs_to_selected_interface_and_uses_its_prefix() {
        let output =
            "2: eth0 inet 192.0.2.2/24\n3: wlan0 inet 169.254.1.1/16\n3: wlan0@if2 inet 198.51.100.191/26";
        let info = parse_interface(output, "wlan0").unwrap();
        assert_eq!(
            info.status(),
            json!({"iface":"wlan0","ipv4":"198.51.100.191","subnet":"198.51.100.128/26"})
        );
        assert!(parse_interface(output, "tun0").is_none());
        for addr in [
            "127.0.0.1/8",
            "169.254.0.1/24",
            "192.0.2.3/33",
            "0.0.0.0/0",
            "bad/24",
        ] {
            assert!(parse_interface(&format!("3: wlan0 inet {addr}"), "wlan0").is_none());
        }
        let ap = Ipv4Addr::from(crate::wifi_ap::AP_IP);
        assert!(parse_interface(&format!("3: wlan0 inet {ap}/24"), "wlan0").is_none());
        for (prefix, net) in [(0, "0.0.0.0/0"), (32, "192.0.2.1/32")] {
            assert_eq!(
                parse_interface(&format!("3: eth0 inet 192.0.2.1/{prefix}"), "eth0")
                    .unwrap()
                    .status()["subnet"],
                net
            );
        }
    }

    #[test]
    fn changes_include_disconnect_and_new_prefix_only_once() {
        let dir = std::env::temp_dir().join(format!("mdns-net-{}", crate::settings::rand_hex(6)));
        std::fs::create_dir_all(&dir).unwrap();
        let mdns = MdnsResponder::new(Store::open(dir.join("settings.json")).unwrap());
        for prefix in [24, 26] {
            let info = parse_interface(&format!("3: wlan0 inet 192.0.2.66/{prefix}"), "wlan0").unwrap();
            assert_eq!(mdns.set_network(info.clone()).unwrap(), mdns.net_status());
            assert!(mdns.set_network(info).is_none());
        }
        assert_eq!(
            mdns.set_network(Network::default()).unwrap(),
            json!({"iface":null,"ipv4":null,"subnet":null})
        );
        assert!(mdns.set_network(Network::default()).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }
}
