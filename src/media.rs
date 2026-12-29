//! Now playing, from the Windows media session API (SMTC).
//!
//! A background thread owns the session manager, listens for change events and
//! sends compact snapshots to the UI. Album art is decoded once per track and
//! downscaled to 192 px, so it costs ~150 KB at most.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use windows::core::HSTRING;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Imaging::{
    BitmapAlphaMode, BitmapBounds, BitmapDecoder, BitmapInterpolationMode, BitmapPixelFormat, BitmapTransform,
    ColorManagementMode, ExifOrientationMode,
};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::IRandomAccessStreamReference;
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

const ART_SIZE: u32 = 192;

#[derive(Clone)]
pub struct Art {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Dark, saturated tint taken from the artwork, for backgrounds.
    pub tint: (u8, u8, u8),
    /// Bright accent from the artwork, for the closed-notch waveform.
    pub accent: (u8, u8, u8),
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub has_session: bool,
    pub title: String,
    pub artist: String,
    pub app: String,
    pub playing: bool,
    pub can_previous: bool,
    pub can_next: bool,
    /// Seconds, already extrapolated to the moment of the snapshot.
    pub position: f64,
    pub duration: f64,
    /// `Some` only when the artwork changed since the previous snapshot.
    pub new_art: Option<Option<Art>>,
}

pub enum Command {
    Refresh,
    PlayPause,
    Next,
    Previous,
    Seek(f64),
}

/// Starts the media worker. `on_update` runs on the worker thread.
pub fn start(on_update: impl Fn(Snapshot) + Send + 'static) -> Sender<Command> {
    let (tx, rx) = channel();
    let events = tx.clone();
    let _ = std::thread::Builder::new()
        .name("media".into())
        .spawn(move || worker(rx, events, on_update));
    tx
}

struct Watched {
    session: Session,
    tokens: [i64; 3],
}

fn worker(rx: Receiver<Command>, tx: Sender<Command>, on_update: impl Fn(Snapshot)) {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let Ok(manager) = Manager::RequestAsync().and_then(|op| op.join()) else {
        return;
    };
    {
        let tx = tx.clone();
        let _ = manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
            let _ = tx.send(Command::Refresh);
            Ok(())
        }));
    }

    let mut watched: Option<Watched> = None;
    let mut art_key = String::new();
    let _ = tx.send(Command::Refresh);

    while let Ok(first) = rx.recv() {
        // Coalesce bursts of events (a track change fires several at once).
        std::thread::sleep(Duration::from_millis(35));
        let mut commands = vec![first];
        while let Ok(more) = rx.try_recv() {
            commands.push(more);
        }

        let session = manager.GetCurrentSession().ok();
        if let Some(session) = &session {
            for command in &commands {
                let _ = match command {
                    Command::Refresh => Ok(()),
                    Command::PlayPause => session.TryTogglePlayPauseAsync().and_then(|op| op.join()).map(|_| ()),
                    Command::Next => session.TrySkipNextAsync().and_then(|op| op.join()).map(|_| ()),
                    Command::Previous => session.TrySkipPreviousAsync().and_then(|op| op.join()).map(|_| ()),
                    Command::Seek(seconds) => session
                        .TryChangePlaybackPositionAsync((seconds * 10_000_000.0) as i64)
                        .and_then(|op| op.join())
                        .map(|_| ()),
                };
            }
        }

        // Follow the current session's events.
        let same = match (&watched, &session) {
            (Some(w), Some(s)) => &w.session == s,
            (None, None) => true,
            _ => false,
        };
        if !same {
            if let Some(old) = watched.take() {
                let _ = old.session.RemoveMediaPropertiesChanged(old.tokens[0]);
                let _ = old.session.RemovePlaybackInfoChanged(old.tokens[1]);
                let _ = old.session.RemoveTimelinePropertiesChanged(old.tokens[2]);
            }
            if let Some(s) = &session {
                let handler = |tx: &Sender<Command>| {
                    let tx = tx.clone();
                    move || {
                        let _ = tx.send(Command::Refresh);
                    }
                };
                let a = handler(&tx);
                let b = handler(&tx);
                let c = handler(&tx);
                let tokens = [
                    s.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
                        a();
                        Ok(())
                    }))
                    .unwrap_or_default(),
                    s.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
                        b();
                        Ok(())
                    }))
                    .unwrap_or_default(),
                    s.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
                        c();
                        Ok(())
                    }))
                    .unwrap_or_default(),
                ];
                watched = Some(Watched {
                    session: s.clone(),
                    tokens,
                });
            }
        }

        let snapshot = match &session {
            Some(s) => snapshot(s, &mut art_key).unwrap_or_default(),
            None => {
                let changed = !art_key.is_empty();
                art_key.clear();
                Snapshot {
                    new_art: changed.then_some(None),
                    ..Default::default()
                }
            }
        };
        on_update(snapshot);
    }
}

fn now_filetime() -> i64 {
    let ft = unsafe { GetSystemTimePreciseAsFileTime() };
    ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64
}

fn snapshot(session: &Session, art_key: &mut String) -> windows::core::Result<Snapshot> {
    let props = session.TryGetMediaPropertiesAsync()?.join()?;
    let title = props.Title()?.to_string();
    let artist = props.Artist()?.to_string();
    let info = session.GetPlaybackInfo()?;
    let playing = info.PlaybackStatus()? == Status::Playing;
    let controls = info.Controls()?;
    let timeline = session.GetTimelineProperties()?;

    let start = timeline.StartTime()?.Duration;
    let end = timeline.EndTime()?.Duration;
    let mut position = timeline.Position()?.Duration - start;
    if playing {
        let updated = timeline.LastUpdatedTime()?.UniversalTime;
        if updated > 0 {
            position += (now_filetime() - updated).max(0);
        }
    }
    let duration = ((end - start).max(0)) as f64 / 1e7;
    let position = (position.max(0) as f64 / 1e7).min(if duration > 0.0 { duration } else { f64::MAX });

    let app = pretty_app_name(&session.SourceAppUserModelId().unwrap_or_default());

    let key = format!("{app}\u{1}{title}\u{1}{artist}");
    let new_art = if key != *art_key {
        *art_key = key;
        Some(props.Thumbnail().ok().and_then(|t| load_art(&t)))
    } else {
        None
    };

    Ok(Snapshot {
        has_session: !title.is_empty() || playing,
        title,
        artist,
        app,
        playing,
        can_previous: controls.IsPreviousEnabled().unwrap_or(true),
        can_next: controls.IsNextEnabled().unwrap_or(true),
        position,
        duration,
        new_art,
    })
}

/// "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify" → "Spotify", "chrome.exe" → "Chrome".
fn pretty_app_name(id: &HSTRING) -> String {
    let id = id.to_string();
    let last = id.rsplit('!').next().unwrap_or(&id);
    let last = last.rsplit(['\\', '/']).next().unwrap_or(last);
    let stem = last
        .strip_suffix(".exe")
        .or_else(|| last.strip_suffix(".EXE"))
        .unwrap_or(last);
    match stem.to_ascii_lowercase().as_str() {
        "msedge" => "Microsoft Edge".into(),
        "chrome" => "Google Chrome".into(),
        "firefox" => "Firefox".into(),
        "brave" => "Brave".into(),
        "opera" => "Opera".into(),
        "zen" => "Zen".into(),
        "vlc" => "VLC".into(),
        _ => {
            let mut chars = stem.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    }
}

fn load_art(reference: &IRandomAccessStreamReference) -> Option<Art> {
    let rgba = decode_square(reference, ART_SIZE)?;
    let (tint, accent) = palette_of(&rgba);
    Some(Art {
        rgba,
        width: ART_SIZE,
        height: ART_SIZE,
        tint,
        accent,
    })
}

/// Decodes an image to `size`×`size` straight RGBA: the short side is scaled to
/// `size` and the centre square is kept (browsers report 16:9 video thumbnails).
pub fn decode_square(reference: &IRandomAccessStreamReference, size: u32) -> Option<Vec<u8>> {
    let stream = reference.OpenReadAsync().ok()?.join().ok()?;
    let decoder = BitmapDecoder::CreateAsync(&stream).ok()?.join().ok()?;
    let (w0, h0) = (decoder.OrientedPixelWidth().ok()?, decoder.OrientedPixelHeight().ok()?);
    if w0 == 0 || h0 == 0 {
        return None;
    }
    let scale = size as f64 / w0.min(h0) as f64;
    let sw = ((w0 as f64 * scale).round() as u32).max(size);
    let sh = ((h0 as f64 * scale).round() as u32).max(size);
    let transform = BitmapTransform::new().ok()?;
    transform.SetScaledWidth(sw).ok()?;
    transform.SetScaledHeight(sh).ok()?;
    transform.SetInterpolationMode(BitmapInterpolationMode::Fant).ok()?;
    transform
        .SetBounds(BitmapBounds {
            X: (sw - size) / 2,
            Y: (sh - size) / 2,
            Width: size,
            Height: size,
        })
        .ok()?;
    let data = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Rgba8,
            BitmapAlphaMode::Straight,
            &transform,
            ExifOrientationMode::RespectExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )
        .ok()?
        .join()
        .ok()?;
    let rgba = data.DetachPixelData().ok()?.to_vec();
    (rgba.len() == (size * size * 4) as usize).then_some(rgba)
}

/// Background tint and bright accent taken from the artwork.
///
/// Tint: the average colour pushed towards a dark, saturated tone (like the
/// Apple Music / Control Center backdrop). Accent: the dominant vivid hue at
/// full brightness, for the waveform in the closed notch (light grey when the
/// artwork has no vivid colour).
fn palette_of(rgba: &[u8]) -> ((u8, u8, u8), (u8, u8, u8)) {
    let (mut r, mut g, mut b, mut n) = (0f32, 0f32, 0f32, 0f32);
    let mut bins = [0f32; 12];
    for px in rgba.as_chunks::<4>().0.iter().step_by(7) {
        let (pr, pg, pb) = (px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0);
        r += pr;
        g += pg;
        b += pb;
        n += 1.0;
        let (h, s, v) = to_hsv(pr, pg, pb);
        if s > 0.35 && v > 0.3 {
            bins[(h / 30.0) as usize % 12] += s * v;
        }
    }
    if n == 0.0 {
        return ((44, 44, 46), (235, 235, 245));
    }
    let (h, s, _) = to_hsv(r / n, g / n, b / n);
    // Keep greys grey; make colours rich but dark enough for white text.
    let s = if s < 0.12 { s } else { (s * 1.25).min(0.75) };
    let tint = from_hsv(h, s, 0.34);

    let (best, weight) = bins
        .iter()
        .enumerate()
        .fold((0, 0f32), |acc, (i, w)| if *w > acc.1 { (i, *w) } else { acc });
    let accent = if weight > n * 0.04 {
        from_hsv(best as f32 * 30.0 + 15.0, 0.62, 1.0)
    } else {
        (235, 235, 245)
    };
    (tint, accent)
}

fn to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let mut h = if delta == 0.0 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / delta) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    if h < 0.0 {
        h += 360.0;
    }
    (h, if max == 0.0 { 0.0 } else { delta / max }, max)
}

fn from_hsv(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match h as u32 % 360 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    (to(r1), to(g1), to(b1))
}
