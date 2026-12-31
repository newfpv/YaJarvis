use crate::{
    led::{Leds, parse_hex},
    led_midi::{MusicLook, Rgb, hue_of},
    music::{Music, PlayingCover},
    plugins::Host,
    settings::{LedSettings, Store},
    vpn::{Proxy, Route},
};
use base64::Engine as _;
use std::{io::{self, Cursor}, net::IpAddr, sync::Arc, time::{Duration, Instant}};

/// Чёрно-белая обложка: тогда и подсветка белая.
pub const WHITE: Rgb = [1.0, 1.0, 1.0];
const MAX_BYTES: usize = 2 * 1024 * 1024;
type Palette = Vec<Rgb>;

/// Берёт топ 1–3 реальных цвета с обложки по убыванию заметности.
/// Без синтеза и придумывания контрастных оттенков: цвета могут быть похожими,
/// а если на обложке нашлось меньше цветов, чем запрошено — используются только они.
fn expand(palette: &[Rgb], count: usize) -> ([Rgb; 3], usize) {
    let used = palette.len().min(count.clamp(1, 3));
    if used == 0 {
        // Резервный цвет пользователя не входит в палитру обложки.
        return ([[0.0; 3]; 3], 0);
    }
    (std::array::from_fn(|i| palette[i.min(used - 1)]), used)
}

fn look(
    settings: &LedSettings,
    display: crate::music::PluginDisplayMode,
    ring: bool,
    colors: [Rgb; 3],
    count: usize,
) -> MusicLook {
    let colors = if count == 0 {
        let (r, g, b) = parse_hex(&settings.music_color);
        [[r, g, b]; 3]
    } else {
        colors
    };
    MusicLook {
        colors,
        count,
        brightness: settings.music_brightness.clamp(5, 100),
        ring_enabled: settings.music && ring,
        mode: settings.music_mode,
        display,
        alice_preset: settings.alice_preset,
        sensitivity: settings.music_sensitivity.clamp(10, 100),
        smoothness: settings.music_smoothness.clamp(0, 100),
    }
}

pub async fn follow(music: Arc<Music>, store: Store, host: Arc<Host>, proxy: Arc<Proxy>, leds: Arc<Leds>) {
    let mut tick = tokio::time::interval(Duration::from_millis(400));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let own_display = crate::hardware::station_model().id == "midi";
    let orion = crate::hardware::station_model().id == "station3";
    let has_midi_music = leds.music_available() || leds.display_available();
    let has_clock = leds.clock_display_available();
    let mut last_cover = None;
    let mut last_title = String::new();
    let mut was_playing = false;
    let mut palette = None::<Palette>;
    let mut pending = None::<tokio::task::JoinHandle<Option<Palette>>>;
    let mut retry_at = Instant::now();
    loop {
        tick.tick().await;
        let settings = store.led_for();
        let playing_now = music.playing();
        if was_playing && !playing_now { leds.release_plugin_on_playback_stop(); }
        was_playing = playing_now;
        // С анимациями Алисы кольцо под её музыку и блютуз рисует прошивка, наше — только для плагинов.
        // Экран Миди прошивка под музыку не занимает (часы Алисы выключены), там эквалайзер всегда наш.
        let hers = crate::alice::draws_ring() && !music.plugin_playing();
        let ring_active = settings.music && !hers && playing_now && leds.music_available();
        let plugin_display = playing_now.then(|| music.playing_display()).flatten();
        let custom_text = plugin_display
            .as_ref()
            .and_then(|d| d.text.as_deref())
            .map(str::trim)
            .is_some_and(|t| !t.is_empty());
        if orion {
            let eq = playing_now && settings.music_display.orion_eq() && !custom_text
                && plugin_display.as_ref().and_then(|d| d.mode).is_none();
            leds.set_orion_playing(eq.then_some(settings.music_display));
        }
        let effective_display = plugin_display
            .as_ref()
            .and_then(|d| d.mode)
            .unwrap_or_else(|| settings.music_display.into());
        let progress_mode = custom_text || effective_display.is_progress();
        let midi_display_style = if custom_text && !effective_display.is_progress() {
            crate::music::PluginDisplayMode::Elapsed
        } else {
            effective_display
        };
        let display_active = playing_now
            && (!hers || own_display)
            && ((leds.display_available() && (effective_display != crate::music::PluginDisplayMode::Off || custom_text))
                || (has_clock && progress_mode));
        let title = if display_active && !custom_text && effective_display == crate::music::PluginDisplayMode::Title {
            music.playing_title()
        } else {
            String::new()
        };
        if title != last_title {
            leds.set_track_title(&title);
            last_title = title;
        }
        if has_clock {
            let progress = if display_active && progress_mode {
                music.playing_progress()
            } else {
                None
            };
            leds.set_music_progress(progress);
        }
        let ring_count = settings.music_mode.cover_count().filter(|_| ring_active);
        // Плагинам (#146) палитра обложки нужна и без подсветки по обложке.
        let feed = crate::plugin_feed::wanted();
        if feed {
            let source = music.playing_cover().map(|c| c.source).unwrap_or_default();
            crate::plugin_feed::publish_track(serde_json::json!({
                "playing": playing_now,
                "title": if playing_now { music.playing_title() } else { String::new() },
                "source": source,
            }));
        }
        // The rear light can follow the track even with the front EQ disabled.
        let rear_cover = orion && playing_now && crate::ambilight::current().is_some_and(|(s, silent)| {
            s.enabled && s.scene != "off" && !silent && (s.auto_music || s.scene == "music")
                && s.music_shape == "legacy" && s.music_colors == "cover"
        });
        let wants_cover = ring_count.is_some() || (feed && playing_now) || rear_cover;
        if !wants_cover {
            if orion { leds.set_ambilight_track(playing_now, &[]); }
            if let Some(old) = pending.take() {
                old.abort();
                retry_at = Instant::now();
            }
            if feed {
                crate::plugin_feed::publish_cover(&[]);
            }
            if has_midi_music {
                if !ring_active && !(display_active && leds.display_available()) {
                    leds.set_music(None);
                } else {
                    leds.set_music(Some(look(&settings, midi_display_style, !hers, [[0.; 3]; 3], 0)));
                }
            }
            continue;
        }
        let playing = music.playing_cover();
        if let Some(key) = playing {
            let now = Instant::now();
            if last_cover.as_ref() != Some(&key) {
                if let Some(old) = pending.take() {
                    old.abort();
                }
                palette = None;
                retry_at = now;
            }
            if pending.as_ref().is_some_and(|job| job.is_finished()) {
                palette = pending.take().unwrap().await.ok().flatten();
            }
            if pending.is_none() && palette.is_none() && now >= retry_at {
                retry_at = now + Duration::from_secs(15);
                let route = match key.source.as_str() {
                    "youtube" => proxy.route("youtube"),
                    "yandex-music" | "alice" => proxy.route("yandex"),
                    _ => Route::Direct,
                };
                pending = Some(tokio::spawn(player_palette(host.clone(), key.clone(), route)));
            }
            last_cover = Some(key);
        } else {
            if let Some(old) = pending.take() { old.abort(); }
            last_cover = None;
            palette = None;
        }
        crate::plugin_feed::publish_cover(palette.as_deref().unwrap_or_default());
        if orion { leds.set_ambilight_track(playing_now, palette.as_deref().unwrap_or_default()); }
        if has_midi_music {
            match ring_count {
                Some(count) => {
                    let (colors, used) = expand(palette.as_deref().unwrap_or_default(), count);
                    leds.set_music(Some(look(&settings, midi_display_style, !hers, colors, used)));
                }
                None if !ring_active && !(display_active && leds.display_available()) => leds.set_music(None),
                None => leds.set_music(Some(look(&settings, midi_display_style, !hers, [[0.; 3]; 3], 0))),
            }
        }
    }
}

async fn player_palette(host: Arc<Host>, playing: PlayingCover, route: Route) -> Option<Palette> {
    let snapshot = Music::player_cover(&host, &playing).await;
    if let Some(url) = snapshot.as_deref()
        && let Some(palette) = load_cover(&route, url).await
    {
        return Some(palette);
    }
    if snapshot.as_deref() == Some(playing.url.as_str()) {
        return None;
    }
    load_cover(&route, &playing.url).await
}

fn art_url(raw: &str) -> Option<reqwest::Url> {
    let raw = raw.trim();
    if raw.is_empty() || raw.len() > 8192 {
        return None;
    }
    let raw = raw.trim_start_matches("//").replace("%%", "400x400");
    let url = if raw.contains("://") {
        reqwest::Url::parse(&raw).ok()?
    } else {
        if raw.starts_with('/') || raw.contains(':') {
            return None;
        }
        reqwest::Url::parse(&format!("https://{raw}")).ok()?
    };
    safe_url(&url).then_some(url)
}

fn safe_url(url: &reqwest::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") || url.port().is_some()
        || !url.username().is_empty() || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_matches(['[', ']']).trim_end_matches('.');
    if let Ok(ip) = host.parse::<IpAddr>() {
        return public_ip(ip);
    }
    host.contains('.') && ![".localhost", ".local", ".internal", ".home.arpa"].iter().any(|suffix| host.ends_with(suffix))
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            a != 0 && a < 224 && !(a == 100 && (64..=127).contains(&b))
                && !(a == 198 && (18..=19).contains(&b))
                && !(a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99)))
                && !ip.is_private() && !ip.is_loopback() && !ip.is_link_local() && !ip.is_documentation()
        }
        IpAddr::V6(ip) => {
            let [a, b, ..] = ip.segments();
            (0x2000..0x4000).contains(&a) && a != 0x2002
                && !(a == 0x2001 && (b < 0x200 || b == 0xdb8))
                && a != 0x3fff
        }
    }
}

struct PublicResolver;

impl reqwest::dns::Resolve for PublicResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0)).await?
                .filter(|address| public_ip(address.ip())).collect();
            if addresses.is_empty() {
                return Err(io::Error::other("У обложки нет публичного адреса").into());
            }
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

async fn load_cover(route: &Route, raw: &str) -> Option<Palette> {
    if let Some(raw) = raw.strip_prefix("data:image/") {
        let (_, payload) = raw.split_once(";base64,")?;
        if payload.len() > MAX_BYTES.div_ceil(3) * 4 {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(payload).ok()?;
        return tokio::task::spawn_blocking(move || decode_palette(&bytes)).await.ok().flatten();
    }
    let url = art_url(raw)?;
    let mut client = reqwest::Client::builder()
        .user_agent(crate::net::user_agent())
        .no_proxy()
        .dns_resolver(Arc::new(PublicResolver))
        .redirect(reqwest::redirect::Policy::custom(|redirect| {
            if redirect.previous().len() < 3 && safe_url(redirect.url())
                && (redirect.url().scheme() == "https" || redirect.previous().iter().all(|url| url.scheme() == "http"))
            { redirect.follow() } else { redirect.stop() }
        }))
        .timeout(Duration::from_secs(7));
    match route {
        Route::Direct => {}
        Route::Blocked(_) => return None,
        Route::Tunnel(tunnel) => {
            let socks = reqwest::Proxy::all(format!("socks5://{}", tunnel.socks))
                .ok()?.basic_auth(&tunnel.user, &tunnel.pass);
            client = client.proxy(socks);
        }
    }
    let mut res = client.build().ok()?.get(url)
        .header(reqwest::header::ACCEPT, "image/webp,image/png,image/jpeg,image/*;q=0.8")
        .send().await.ok()?;
    if !res.status().is_success() || res.content_length().is_some_and(|len| len > MAX_BYTES as u64) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await.ok()? {
        if chunk.len() > MAX_BYTES - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || decode_palette(&bytes)).await.ok().flatten()
}

fn decode_palette(bytes: &[u8]) -> Option<Palette> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2400);
    limits.max_image_height = Some(2400);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    // Усреднение соседних пикселей при уменьшении картинки придумало бы новые цвета.
    let image = reader.decode().ok()?.resize(48, 48, image::imageops::FilterType::Nearest).to_rgba8();
    cover_palette(image.pixels().map(|p| p.0))
}

/// Яркие оттенки обложки по убыванию заметности. Белое, серое и чёрное не берём вовсе:
/// подсветке нужны насыщенные контрастные цвета. Если цвета на обложке нет совсем
/// (только белое, чёрное и серое, а оттенки — лишь шум сжатия и сглаживание линий) — белый.
fn cover_palette(pixels: impl Iterator<Item = [u8; 4]>) -> Option<Palette> {
    // Группируем близкие тона для ранжирования. Представитель каждой группы —
    // реально встреченный пиксель с наибольшим суммарным весом, без усреднения RGB.
    let mut bins = [0.0f64; 360];
    let mut samples = std::collections::BTreeMap::new();
    let mut opaque = 0usize;
    for [r, g, b, alpha] in pixels {
        if alpha < 32 {
            continue;
        }
        opaque += 1;
        let rgb = [r, g, b].map(|v| f64::from(v) / 255.0);
        let Some(hue) = hue_of(rgb) else { continue };
        let high = rgb[0].max(rgb[1]).max(rgb[2]);
        let chroma = high - rgb[0].min(rgb[1]).min(rgb[2]);
        let weight = chroma * chroma * f64::from(alpha) / 255.0;
        let bin = hue as usize % bins.len();
        bins[bin] += weight;
        *samples.entry((bin, [r, g, b])).or_insert(0.0) += weight;
    }
    let total: f64 = bins.iter().sum();
    if opaque > 0 && total / (opaque as f64) < 0.008 {
        return Some(vec![WHITE]);
    }
    let mut best = [(0.0, [0u8; 3]); 360];
    for ((bin, rgb), weight) in samples {
        if weight > best[bin].0 { best[bin] = (weight, rgb); }
    }
    // У градиента три самых частых тона могут отличаться на 1°. Первый оставляем
    // доминирующим. Для следующих учитываем и вес, и отличие от уже выбранных.
    // Единичные артефакты JPEG не должны выигрывать из-за большого контраста.
    let mut colors = Palette::with_capacity(3);
    let min_weight = (total * 0.003).min(bins.iter().copied().fold(0.0, f64::max));
    for _ in 0..3 {
        let mut next = None;
        let mut score = 0.0;
        for (i, &weight) in bins.iter().enumerate() {
            if weight <= 0.0 || weight < min_weight { continue; }
            let rgb = best[i].1;
            let peak = f64::from(*rgb.iter().max().unwrap());
            let color = rgb.map(|c| f64::from(c) / peak);
            let gap = colors.iter().map(|old| {
                color.iter().zip(old).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max)
            }).fold(1.0, f64::min);
            let rank = weight * (gap / 0.22).min(1.0).powi(2);
            if rank > score {
                score = rank;
                next = Some(color);
            }
        }
        let Some(color) = next else { break };
        colors.push(color);
    }
    (!colors.is_empty()).then_some(colors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::MusicLedMode;
    use crate::led_midi::{hue_gap, vivid};

    #[test]
    fn missing_art_uses_only_the_configured_colour_until_the_cover_arrives() {
        for mode in [MusicLedMode::CoverOne, MusicLedMode::CoverTwo, MusicLedMode::CoverThree, MusicLedMode::Gradient] {
            let mut s = LedSettings { music: true, music_color: "#ff8800".into(), music_mode: mode, ..Default::default() };
            let n = mode.cover_count().unwrap();
            let (colors, used) = expand(&[], n);
            let fallback = look(&s, s.music_display.into(), true, colors, used);
            assert!(fallback.ring_enabled);
            assert_eq!(fallback.count, 0);
            assert_eq!(fallback.colors, [[1.0, 136.0/255.0, 0.0]; 3]);
            let (colors, used) = expand(&[[0., 1., 0.]], n);
            let art = look(&s, s.music_display.into(), true, colors, used);
            assert_eq!(art.count, 1);
            assert_eq!(art.colors, [[0., 1., 0.]; 3]);
            s.music = false;
            assert!(!look(&s, s.music_display.into(), true, colors, 0).ring_enabled);
        }
    }

    #[test]
    fn close_shades_keep_pixel_ratios() {
        let pixels = [[200, 80, 40, 255], [200, 80, 40, 255], [200, 90, 40, 255]];
        let palette = cover_palette(pixels.into_iter()).unwrap();
        assert_eq!(palette, [[1.0, 0.4, 0.2], [1.0, 0.45, 0.2]]);
        assert_eq!(expand(&[], 3), ([[0.0; 3]; 3], 0));
    }

    #[test]
    fn cover_colours_are_vivid_and_never_white_grey_or_black() {
        let pixels = std::iter::repeat_n([0, 0, 0, 255], 100)
            .chain(std::iter::repeat_n([255, 255, 255, 255], 200))
            .chain(std::iter::repeat_n([140, 40, 20, 255], 20));
        let palette = cover_palette(pixels).unwrap();
        assert_eq!(palette.len(), 1);
        let hue = hue_of(palette[0]).unwrap();
        assert!(hue < 20.0, "{hue}");
        assert!(palette[0].iter().cloned().fold(0.0, f64::max) > 0.95, "полная яркость: {:?}", palette[0]);
        assert_eq!(cover_palette([[255; 4], [0, 0, 0, 255], [128, 128, 128, 255]].into_iter()), Some(vec![WHITE]));
    }

    #[test]
    fn black_and_white_line_art_cover_is_white_not_red() {
        // белая бумага, чёрные линии и тёплые полутона сглаживания по краям линий
        let pixels = std::iter::repeat_n([250, 248, 244, 255], 1800)
            .chain(std::iter::repeat_n([20, 20, 22, 255], 300))
            .chain(std::iter::repeat_n([70, 52, 45, 255], 200))
            .chain(std::iter::repeat_n([120, 100, 90, 255], 100));
        let palette = cover_palette(pixels).unwrap();
        assert_eq!(palette, vec![WHITE]);
        assert_eq!(expand(&palette, 2), ([WHITE; 3], 1));
    }

    #[test]
    fn gradient_does_not_fill_all_slots_with_near_duplicates_or_jpeg_noise() {
        let pixels = std::iter::repeat_n([255, 96, 24, 255], 400)
            .chain(std::iter::repeat_n([255, 100, 24, 255], 380))
            .chain(std::iter::repeat_n([255, 104, 24, 255], 360))
            .chain(std::iter::repeat_n([255, 32, 0, 255], 100))
            .chain(std::iter::repeat_n([255, 170, 55, 255], 80))
            .chain([[0, 255, 0, 255]]);
        let palette = cover_palette(pixels).unwrap();
        assert_eq!(palette, [[255, 96, 24], [255, 32, 0], [255, 170, 55]]
            .map(|rgb| rgb.map(|c| f64::from(c) / 255.0)));
        for mode in [MusicLedMode::CoverOne, MusicLedMode::Gradient, MusicLedMode::CoverTwo, MusicLedMode::CoverThree] {
            let n = mode.cover_count().unwrap();
            let (colors, used) = expand(&palette, n);
            let settings = LedSettings { music_mode: mode, ..Default::default() };
            let frame = look(&settings, settings.music_display.into(), true, colors, used);
            assert_eq!(frame.mode, mode);
            for (i, pos) in [0.0, 0.5, 1.0].into_iter().enumerate() {
                assert_eq!(frame.cover_color(pos), palette[i.min(n - 1)]);
            }
        }
    }

    #[test]
    fn takes_top_cover_colours_without_synthesizing() {
        let pixels = std::iter::repeat_n([255, 0, 0, 255], 30)
            .chain(std::iter::repeat_n([255, 60, 0, 255], 25))
            .chain(std::iter::repeat_n([0, 80, 255, 255], 15));
        let palette = cover_palette(pixels).unwrap();

        let (one, used_one) = expand(&palette, 1);
        assert_eq!(used_one, 1);
        assert!(hue_of(one[0]).unwrap() < 10.0);

        // Похожие цвета (красный и оранжевый) берутся как есть, без отбрасывания.
        let (two, used_two) = expand(&palette, 2);
        assert_eq!(used_two, 2);
        let gap = hue_gap(hue_of(two[0]).unwrap(), hue_of(two[1]).unwrap());
        assert!(gap < 30.0, "ожидаются два самых заметных близких цвета: {gap}");

        let (three, used_three) = expand(&palette, 3);
        assert_eq!(used_three, 3);
        assert!(hue_gap(hue_of(three[2]).unwrap(), 220.0) < 25.0);

        // Однотонная обложка — никаких синтетических противоположных цветов/треугольников.
        let mono = vec![vivid(25.0)];
        for count in [1, 2, 3] {
            let (colors, used) = expand(&mono, count);
            assert_eq!(used, 1, "нельзя выдумывать цвета для однотонной обложки");
            for c in colors {
                assert!(hue_gap(hue_of(c).unwrap(), 25.0) < 2.0, "{colors:?}");
            }
        }

        // Два близких оттенка при запросе 3 — берёт ровно 2, третий не придумывает.
        let pair = vec![vivid(25.0), vivid(40.0)];
        let (actual, used_pair) = expand(&pair, 3);
        assert_eq!(used_pair, 2);
        assert!(hue_gap(hue_of(actual[0]).unwrap(), 25.0) < 2.0);
        assert!(hue_gap(hue_of(actual[1]).unwrap(), 40.0) < 2.0);
    }

    #[test]
    fn accepts_plugin_cdn_urls_and_rejects_local_targets() {
        assert!(art_url("https://avatars.yandex.net/get-music-content/123/400x400").is_some());
        assert!(art_url("https://i.ytimg.com/vi/abc/mqdefault.jpg").is_some());
        assert!(art_url("https://cdn.example.net/image.png").is_some());
        assert!(art_url("https://i.ytimg.com:8080/a").is_none());
        assert!(art_url("https://localhost/a").is_none());
        assert!(art_url("http://169.254.169.254/a").is_none());
        assert!(art_url("https://[::ffff:127.0.0.1]/a").is_none());
        assert!(art_url("https://speaker.local/a").is_none());
        assert_eq!(art_url("//avatars.mds.yandex.net/get-music-content/123/%%").unwrap().as_str(),
            "https://avatars.mds.yandex.net/get-music-content/123/400x400");
    }
}
