use super::*;
use crate::{
    music::Music,
    plugins::{Hooks, Host},
};
use serde_json::json;

const DEVICE: &str = "/org/bluez/hci0/dev_F4_00_00_00_00_01";
const OTHER: &str = "/org/bluez/hci0/dev_E4_10_10_10_10_12";

fn player(path: &str, status: &str) -> String {
    format!(
        r#"
         object path "{path}"
               string "org.bluez.MediaControl1"
                  string "Connected"
                  variant          boolean true
                  string "Player"
                  variant          object path "{path}/player0"
         object path "{path}/player0"
               string "org.bluez.MediaPlayer1"
                  string "Name"
                  variant          string "YouTube"
                  string "Status"
                  variant          string "{status}"
                  string "Type"
                  variant          string "Audio"
         object path "{path}/player0/NowPlaying"
               string "org.bluez.MediaFolder1"
    "#
    )
}

fn stream(uuid: &str, state: &str) -> String {
    format!(
        r#"
        object path "{DEVICE}/sep1/fd0"
            string "org.bluez.MediaTransport1"
            string "State"
            variant       string "{state}"
            string "UUID"
            variant       string "0000{uuid}-0000-1000-8000-00805f9b34fb"
    "#
    )
}

#[test]
fn selects_one_playing_player_ignoring_device_references_and_idle_links() {
    let a = player(DEVICE, "paused");
    let b = player(OTHER, "playing");
    for snapshot in [format!("{a}{b}"), format!("{b}{a}")] {
        let r = read_remote(&snapshot, Some(DEVICE)).unwrap();
        assert_eq!(r.device, OTHER);
        assert!(r.active() && r.control);
        assert_eq!(r.player, Some(format!("{OTHER}/player0")));
    }
    assert!(read_remote(&a, None).unwrap().paused);
    assert!(read_remote(&format!("object path \"{DEVICE}\"\nstring \"org.bluez.MediaControl1\"\nstring \"Connected\"\nvariant boolean false"), None).is_none());
    assert!(read_remote("", None).is_none());
}

#[test]
fn detects_audio_without_avrcp_but_not_headphones_or_idle_transport() {
    let r = read_remote(&stream("110B", "active"), None).unwrap();
    assert!(r.active() && r.player.is_none() && !r.control);
    assert!(read_remote(&stream("110a", "active"), None).is_none());
    assert!(read_remote(&stream("110b", "idle"), None).is_none());
    assert!(read_remote(&stream("110b", "pending"), None).is_none());
    let paused = player(DEVICE, "paused") + &stream("110b", "active");
    assert!(!read_remote(&paused, None).unwrap().active());
}

#[test]
fn voice_commands_and_swipes_follow_phone_after_pause_not_an_older_local_track() {
    let mut f = Focus::default();
    let t = Instant::now();
    let connect = |status| read_remote(&player(DEVICE, status), None);
    f.update(connect("paused"), t);
    assert!(!f.playing(t) && !f.recent(t));
    assert!(f.target("resume", true, t).is_none());
    f.update(connect("playing"), t);
    for (phrase, method) in [
        ("пауза", "Pause"),
        ("дальше", "Next"),
        ("следующий трек", "Next"),
        ("предыдущий", "Previous"),
    ] {
        let (op, _, _) = crate::music::command(phrase).unwrap();
        assert_eq!(f.target(op, true, t).unwrap().1, method);
    }
    assert_eq!(f.target("toggle", true, t).unwrap().1, "Pause");
    f.update(connect("paused"), t);
    assert!(f.recent(t));
    for op in ["toggle", crate::music::command("продолжи").unwrap().0] {
        assert_eq!(f.target(op, true, t).unwrap().1, "Play");
    }
    assert!(f.target("resume", true, t + STALE).is_none());
    f.update(None, t);
    assert!(f.target("resume", false, t).is_none());
    assert!(!f.recent(t));
}

#[test]
fn explicit_local_play_takes_priority_until_the_phone_actually_restarts() {
    let mut f = Focus::default();
    let t = Instant::now();
    f.update(read_remote(&player(DEVICE, "playing"), None), t);
    f.yielding = Some(t);
    assert!(!f.playing(t));
    assert!(f.target("resume", true, t).is_none());
    f.update(read_remote(&player(DEVICE, "paused"), None), t);
    assert!(!f.recent(t));
    assert!(f.target("toggle", true, t).is_none());
    f.update(read_remote(&player(DEVICE, "playing"), None), t);
    assert!(f.playing(t));
}

#[cfg(feature = "lua")]
#[tokio::test]
async fn phone_start_pauses_youtube_without_losing_position_or_auto_resuming() {
    let dir = std::env::temp_dir().join(format!("phone-music-{}", crate::settings::rand_hex(6)));
    let plugin = dir.join("plugins/youtube");
    std::fs::create_dir_all(&plugin).unwrap();
    std::fs::write(dir.join("plugins.json"), r#"{"youtube":{"enabled":true}}"#).unwrap();
    std::fs::write(
        plugin.join("plugin.json"),
        json!({"id":"youtube","name":"YouTube","version":"0.1.0",
        "kind":"lua","category":"media","main":"main.lua","provides":["music"]})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        plugin.join("main.lua"),
        r#"
        local s = {active=true,cur={ID="video",Title="Курс"},pos=42}
        return { music = function(req)
            if req.op == "play" or req.op == "resume" then s.playing=true; s.paused=false
            elseif req.op == "pause" then s.playing=false; s.paused=true
            elseif req.op == "stop" or req.op == "related" then s.pos=0 end
            return {state=s}
        end }
    "#,
    )
    .unwrap();
    let host = Host::new(dir.clone(), Hooks::default());
    host.load().await;
    let m = Music::default();
    m.start_default(&host).await.unwrap();
    let status = |s: &str| {
        m.phone
            .0
            .lock()
            .unwrap()
            .update(read_remote(s, None), Instant::now())
    };
    status(&player(DEVICE, "paused"));
    m.pause_for_phone(&host).await;
    assert!(m.local_playing());
    assert_eq!(m.step_channel(), Some(crate::speakervol::Channel::Music));
    status(&player(DEVICE, "playing"));
    m.pause_for_phone(&host).await;
    assert!(!m.local_playing() && m.playing() && m.state().paused);
    assert_eq!(m.volume_action("тише"), Some(crate::speakervol::VolumeAction::Step(-1)));
    assert_eq!(m.volume_action("громче на колонке"), Some(crate::speakervol::VolumeAction::StationStep(1)));
    assert_eq!(m.state().pos, 42.);
    assert_eq!(m.active_provider_id().as_deref(), Some("youtube"));
    assert_eq!(
        m.control(&host, "что играет").await.as_deref(),
        Some("Играет по Bluetooth.")
    );
    // Источник без AVRCP не должен посылать «дальше» в локальную очередь.
    status(&stream("110b", "active"));
    assert!(
        m.control(&host, "дальше")
            .await
            .unwrap()
            .contains("не принял")
    );
    assert_eq!(m.state().pos, 42.);
    status("");
    assert!(!m.playing() && m.state().paused);
    assert_eq!(m.step_channel(), Some(crate::speakervol::Channel::Voice));
    assert_eq!(
        m.control(&host, "продолжи").await.as_deref(),
        Some("Продолжаю.")
    );
    assert!(m.local_playing());
    assert_eq!(m.state().pos, 42.);
    drop(host);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn phone_volume_limits_do_not_wrap_or_claim_an_unknown_level() {
    assert_eq!(next_phone_volume(127, 1), 127);
    assert_eq!(next_phone_volume(0, -1), 0);
    assert_eq!(next_phone_volume(64, -1), 52);
    assert_eq!(next_phone_volume(64, 1), 76);
    assert_eq!((phone_level(0), phone_level(64), phone_level(127)), (0, 5, 10));
    assert!(!PhoneStep::Relative.reply().contains("из 10"));
    let phone = Phone::default();
    assert_eq!(phone.volume_percent(), None);
    let data = stream("110b", "active") + "string \"Volume\"\nvariant uint16 127";
    phone.0.lock().unwrap().update(read_remote(&data, None), Instant::now());
    assert_eq!(phone.volume_percent(), Some(100));
    phone.0.lock().unwrap().update(None, Instant::now());
    assert_eq!(phone.volume_percent(), None);
}

#[test]
fn paused_volume_never_overrides_an_active_transport() {
    let paused = player(DEVICE, "paused");
    let idle = stream("110b", "idle").replace("/sep1/", "/sep2/") + "string \"Volume\"\nvariant uint16 127";
    let active = stream("110b", "active") + "string \"Volume\"\nvariant uint16 32";
    let r = read_remote(&format!("{paused}{idle}"), None).unwrap();
    assert_eq!(r.transport_volume, Some((format!("{DEVICE}/sep2/fd0"), 127)));
    assert!(!r.active());
    for snapshot in [format!("{active}{idle}"), format!("{idle}{active}")] {
        let r = read_remote(&snapshot, None).unwrap();
        assert_eq!(r.transport_volume, Some((format!("{DEVICE}/sep1/fd0"), 32)));
        assert!(r.active());
    }
    let missing = stream("110b", "active") + &idle;
    assert_eq!(read_remote(&missing, None).unwrap().transport_volume, None);
}

#[test]
fn absolute_volume_is_bound_to_the_playing_sink() {
    let v = r#"string "Volume"
        variant uint16 64"#;
    let data = stream("110b","active") + v;
    let remote = read_remote(&data, None).unwrap();
    assert_eq!(remote.transport_volume, Some((format!("{DEVICE}/sep1/fd0"), 64)));
    assert!(read_remote(&data.replace("uint16 64","uint16 200"), None).unwrap().transport_volume.is_none());
    assert!(read_remote(&data.replace("110b", "110a"), None).is_none());
}

#[test]
fn stereo_capture_only_uses_an_active_bluealsa_device() {
    let phone = Phone::default();
    let now = Instant::now();
    assert!(phone.stereo_input().is_none());
    let remote = Remote {
        device: "/org/bluez/hci0/dev_12_34_56_78_9A_BC".into(),
        stream: true,
        ..Default::default()
    };
    phone.0.lock().unwrap().update(Some(remote.clone()), now);
    assert_eq!(phone.stereo_input().as_deref(), Some("12:34:56:78:9A:BC"));
    assert!(phone.same_stereo_input("12_34_56_78_9A_BC"));
    assert!(!phone.same_stereo_input("12_34_56_78_9A_BD"));
    // AVRCP can still report "playing" after the audio transport disappears.
    phone.0.lock().unwrap().update(Some(Remote {
        playing: true, stream: false, ..remote.clone()
    }), now);
    assert!(phone.stereo_input().is_none());
    assert!(!phone.same_stereo_input("12_34_56_78_9A_BC"));
    phone.0.lock().unwrap().update(Some(remote.clone()), now);
    assert!(phone.same_stereo_input("12_34_56_78_9A_BC"));
    phone.0.lock().unwrap().update(Some(Remote { paused: true, ..remote.clone() }), now);
    assert!(!phone.same_stereo_input("12_34_56_78_9A_BC"));
    phone.0.lock().unwrap().update(Some(Remote { device: "invalid".into(), ..remote }), now);
    assert!(phone.stereo_input().is_none());
}
