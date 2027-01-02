//! Strict import boundary for untrusted observations and display-free sessions.
use deskdive_adapters::{IpcStopListener, start_ipc_stop_listener};
use deskdive_core::{
    ActiveWindowInfo, CaptureTimestamp, ChangedTile, EncodedImage, Observation, PixelRect,
    PositionSource, SessionClock, ViewportTransform,
};
use serde::Deserialize;
use std::{fs, path::Path, sync::Arc};

// Serde also accepts positional arrays for structs. Require JSON objects at every depth.
struct JsonObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for JsonObject<T> {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Fields<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Fields<T> {
            type Value = T;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }
        de.deserialize_map(Fields(std::marker::PhantomData))
            .map(Self)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedObservationDto {
    id: u64,
    surface_id: u64,
    acquired: JsonObject<ImportedTimestamp>,
    transform: JsonObject<ImportedTransform>,
    roi: Option<JsonObject<ImportedRect>>,
    base_observation_id: Option<u64>,
    changed_tiles: Vec<JsonObject<ImportedTile>>,
    dhash: u64,
    encoded: Option<JsonObject<ImportedImage>>,
    active_window: Option<JsonObject<ImportedWindow>>,
    scene_revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportedWindow {
    app_id: Option<String>,
    title: Option<String>,
    surface_id: Option<String>,
    bounds: Option<JsonObject<ImportedRect>>,
}

macro_rules! import_fields {
    ($dto:ident => $core:ident { $($field:ident: $ty:ty),+ $(,)? }) => {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct $dto { $($field: $ty),+ }

        impl From<JsonObject<$dto>> for $core {
            fn from(JsonObject(value): JsonObject<$dto>) -> Self {
                Self { $($field: value.$field),+ }
            }
        }
    };
}
import_fields!(ImportedTimestamp => CaptureTimestamp {
    mono_us: u64, bracket_end_us: Option<u64>, source: PositionSource,
});
import_fields!(ImportedTransform => ViewportTransform {
    monitor_id: String, virtual_x: i32, virtual_y: i32, width: u32, height: u32, scale_factor: f64,
});
import_fields!(ImportedRect => PixelRect { x: i32, y: i32, width: u32, height: u32 });
import_fields!(ImportedTile => ChangedTile { x: u16, y: u16, width: u16, height: u16 });
import_fields!(ImportedImage => EncodedImage {
    mime: String, bytes: Vec<u8>, width: u32, height: u32, sha256: String,
});

impl From<ImportedObservationDto> for Observation {
    fn from(dto: ImportedObservationDto) -> Self {
        Self {
            id: dto.id,
            surface_id: dto.surface_id,
            acquired: dto.acquired.into(),
            transform: dto.transform.into(),
            roi: dto.roi.map(Into::into),
            base_observation_id: dto.base_observation_id,
            changed_tiles: dto.changed_tiles.into_iter().map(Into::into).collect(),
            dhash: dto.dhash,
            encoded: dto.encoded.map(|image| Arc::new(image.into())),
            active_window: dto.active_window.map(|JsonObject(win)| ActiveWindowInfo {
                app_id: win.app_id,
                title: win.title,
                surface_id: win.surface_id,
                bounds: win.bounds.map(Into::into),
            }),
            scene_revision: dto.scene_revision,
        }
    }
}

fn valid_jpeg_tables(mut tables: &[u8], marker: u8) -> Option<(u8, u8)> {
    if tables.is_empty() {
        return None;
    }
    let (mut first, mut second) = (0u8, 0u8);
    while let Some((&header, mut data)) = tables.split_first() {
        let (class, id) = (header >> 4, header & 15);
        if class > 1 || id >= 4 {
            return None;
        }
        let size = if marker == 0xdb {
            first |= 1 << id;
            64 << class
        } else {
            let (counts, symbols) = data.split_at_checked(16)?;
            let count = counts.iter().map(|&n| usize::from(n)).sum::<usize>();
            if count > 256 {
                return None;
            }
            if class == 0 {
                first |= 1 << id;
            } else {
                second |= 1 << id;
            }
            data = symbols;
            count
        };
        let next = data.get(size..)?;
        tables = next;
    }
    Some((first, second))
}

fn is_valid_jpeg(bytes: &[u8], expected_w: u32, expected_h: u32) -> bool {
    let Some(mut rest) = bytes.strip_prefix(&[0xff, 0xd8]) else {
        return false;
    };
    let (mut frame, mut scan) = (None, false);
    let (mut dqt_mask, mut dht_dc_mask, mut dht_ac_mask) = (0u8, 0u8, 0u8);
    let mut sof_components = Vec::<(u8, u8)>::new();
    loop {
        if scan {
            let Some(start) = rest.iter().position(|&b| b == 0xff) else {
                return false;
            };
            rest = &rest[start..];
        }
        let [0xff, marker, tail @ ..] = rest else {
            return false;
        };
        match marker {
            0xff => {
                rest = &rest[1..];
                continue;
            }
            0x00 | 0xd0..=0xd7 if scan => {
                rest = tail;
                continue;
            }
            0xd9 => return scan && tail.is_empty(),
            0x00..=0xbf | 0xd0..=0xd8 => return false,
            _ => {}
        }
        let [hi, lo, ..] = tail else { return false };
        let len = usize::from(u16::from_be_bytes([*hi, *lo]));
        let Some(body) = tail.get(2..len) else {
            return false;
        };
        rest = &tail[len..];
        scan = false;
        match marker {
            0xdb | 0xc4 => {
                let Some((a, b)) = valid_jpeg_tables(body, *marker) else {
                    return false;
                };
                if *marker == 0xdb {
                    dqt_mask |= a;
                } else {
                    dht_dc_mask |= a;
                    dht_ac_mask |= b;
                }
            }
            0xc0 | 0xc2 => {
                let [p, h1, h2, w1, w2, count, components @ ..] = body else {
                    return false;
                };
                let w = u32::from(u16::from_be_bytes([*w1, *w2]));
                let h = u32::from(u16::from_be_bytes([*h1, *h2]));
                if frame.is_some()
                    || (*p != 8 && !(*marker == 0xc2 && *p == 12))
                    || w == 0
                    || h == 0
                    || (w, h) != (expected_w, expected_h)
                    || *count == 0
                    || components.len() != 3 * usize::from(*count)
                {
                    return false;
                }
                for &[cid, hv, tq] in components.as_chunks::<3>().0 {
                    if !(1..=4).contains(&(hv >> 4))
                        || !(1..=4).contains(&(hv & 15))
                        || tq >= 4
                        || sof_components.iter().any(|&(seen, _)| seen == cid)
                    {
                        return false;
                    }
                    sof_components.push((cid, tq));
                }
                frame = Some(*marker);
            }
            0xda => {
                let [count, scan_body @ .., ss, se, ah_al] = body else {
                    return false;
                };
                let (ah, al) = (ah_al >> 4, ah_al & 15);
                let valid_scan = match frame {
                    Some(0xc0) => (*ss, *se, *ah_al) == (0, 63, 0),
                    Some(0xc2) => {
                        ss <= se
                            && *se <= 63
                            && (if *ss == 0 { *se == 0 } else { *count == 1 })
                            && ah <= 13
                            && al <= 13
                            && (ah == 0 || ah == al + 1)
                    }
                    _ => false,
                };
                if !valid_scan
                    || dqt_mask == 0
                    || (dht_dc_mask == 0 && dht_ac_mask == 0)
                    || *count == 0
                    || body.len() != 4 + 2 * usize::from(*count)
                    || !sof_components
                        .iter()
                        .all(|&(_, tq)| (dqt_mask & (1 << tq)) != 0)
                    || scan_body.as_chunks::<2>().0.iter().any(|&[cs, td_ta]| {
                        let (td, ta) = (td_ta >> 4, td_ta & 15);
                        !sof_components.iter().any(|&(cid, _)| cid == cs)
                            || td >= 4
                            || ta >= 4
                            || (*ss == 0 && (dht_dc_mask & (1 << td)) == 0)
                            || (*se != 0 && (dht_ac_mask & (1 << ta)) == 0)
                    })
                    || rest.starts_with(&[0xff, 0xd9])
                {
                    return false;
                }
                scan = true;
            }
            _ => {}
        }
    }
}

pub(crate) fn load_imported(
    fixture_path: Option<&Path>,
    monitor_override: Option<&str>,
) -> Result<Option<Observation>, String> {
    fixture_path
        .map(|path| {
            let raw = fs::read_to_string(path).map_err(|e| {
                format!(
                    "failed to read --observation-json `{}`: {e}",
                    path.display()
                )
            })?;
            let invalid =
                |reason: &str| format!("invalid --observation-json `{}`: {reason}", path.display());
            if !raw.trim_start().starts_with('{') {
                return Err(invalid("expected an object"));
            }
            let mut obs = Observation::from(
                serde_json::from_str::<ImportedObservationDto>(&raw)
                    .map_err(|e| invalid(&e.to_string()))?,
            );
            let bounds = PixelRect {
                x: obs.transform.virtual_x,
                y: obs.transform.virtual_y,
                width: obs.transform.width,
                height: obs.transform.height,
            };
            if obs.transform.checked_logical_size().is_none() {
                return Err(invalid("invalid transform dimensions or scale factor"));
            }
            if obs
                .roi
                .is_some_and(|roi| !deskdive_core::validate_roi_strict(bounds, roi))
            {
                return Err(invalid("empty or out-of-bounds ROI"));
            }
            if let Some(enc) = &obs.encoded {
                if enc.bytes.is_empty() || enc.bytes.len() > 8 * 1024 * 1024 {
                    return Err(invalid("encoded bytes must be non-empty and at most 8 MiB"));
                }
                if enc.width == 0 || enc.height == 0 {
                    return Err(invalid("encoded dimensions must be non-zero"));
                }
                if enc.mime != "image/jpeg" || !is_valid_jpeg(&enc.bytes, enc.width, enc.height) {
                    return Err(invalid("invalid JPEG image"));
                }
            }
            if let Some(m) = monitor_override {
                obs.transform.monitor_id = m.to_string();
            }
            Ok(obs)
        })
        .transpose()
}

// Imported protocol sessions can opt into a dedicated Stop endpoint. They
// never bind the default desktop endpoint or provide a local rearm command.
pub(crate) fn imported_stop_listener(
    stop: impl Fn() -> u32 + Send + Sync + 'static,
) -> Option<IpcStopListener> {
    let endpoint = std::env::var("DESKDIVE_IPC_SOCKET")
        .ok()
        .filter(|s| !s.trim().is_empty())?;
    start_ipc_stop_listener(Some(&endpoint), stop).ok()
}

pub(crate) fn headless_observation(
    monitor_override: Option<&str>,
    clock: &SessionClock,
) -> Observation {
    Observation {
        id: 1,
        surface_id: 1,
        acquired: CaptureTimestamp {
            mono_us: clock.now_us(),
            bracket_end_us: None,
            source: PositionSource::Estimated,
        },
        transform: ViewportTransform {
            monitor_id: monitor_override.unwrap_or("primary").to_string(),
            virtual_x: 0,
            virtual_y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
        },
        roi: None,
        base_observation_id: None,
        changed_tiles: Vec::new(),
        dhash: 0,
        encoded: None,
        active_window: None,
        scene_revision: 1,
    }
}
