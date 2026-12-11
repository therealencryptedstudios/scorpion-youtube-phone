use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc, Mutex, OnceLock, RwLock},
    time::{Duration, Instant},
};

use windows::{core::Interface, Win32::Graphics::{Direct3D12::*, Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_SAMPLE_DESC}}};

use crate::{barriers, host::HostList};

const WIDTH: u32 = 512;
const HEIGHT: u32 = 1024;
const PITCH: u32 = WIDTH * 4;
const FRAME_BYTES: usize = (PITCH * HEIGHT) as usize;
const SAMPLE_TOP: u32 = 304;
const SAMPLE_HEIGHT: u32 = 624;
const SAMPLE_BYTES: usize = (PITCH * SAMPLE_HEIGHT) as usize;

type FrameSlot = RwLock<Option<Arc<[u8]>>>;
static FRAME: FrameSlot = RwLock::new(None);
static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);
static PLAYER: OnceLock<mpsc::Sender<u8>> = OnceLock::new();

pub(crate) fn configured() -> bool {
    static CONFIGURED: OnceLock<bool> = OnceLock::new();
    *CONFIGURED.get_or_init(|| std::env::var_os("SCORPION_PHONE_MEDIA").is_some_and(|path| !path.is_empty()))
}

fn start_player() {
    PLAYER.get_or_init(|| {
        let (commands, receiver) = mpsc::channel();
        let Some(path) = std::env::var_os("SCORPION_PHONE_MEDIA") else {
            return commands;
        };
        if let Err(error) = std::thread::Builder::new().name("scorpion-phone-media".into()).spawn(move || {
            use std::os::windows::process::CommandExt;
            let mut child = match Command::new(&path)
                .arg(std::process::id().to_string())
                .stdout(Stdio::piped())
                .stdin(Stdio::piped())
                .creation_flags(0x0800_0000)
                .spawn()
            {
                Ok(child) => child,
                Err(error) => {
                    tracing::warn!(?path, %error, "phone media player could not start");
                    return;
                }
            };
            if let Some(mut input) = child.stdin.take() {
                let _ = std::thread::Builder::new().name("scorpion-phone-commands".into()).spawn(move || {
                    for command in receiver {
                        if input.write_all(&[command]).is_err() {
                            break;
                        }
                    }
                });
            }
            if let Some(mut pipe) = child.stdout.take() {
                let _ = read_frames(&mut pipe);
            }
            if let Ok(mut slot) = FRAME.write() {
                *slot = None;
            }
            let _ = child.wait();
        }) {
            tracing::warn!(%error, "phone media worker could not start");
        }
        commands
    });
}

fn read_frames(pipe: &mut impl Read) -> std::io::Result<()> {
    let mut tag = [0u8];
    loop {
        pipe.read_exact(&mut tag)?;
        let frame = match tag[0] {
            0 => None,
            2 => {
                EXIT_REQUESTED.store(true, Ordering::Release);
                continue;
            }
            1 => {
                let mut pixels = vec![0u8; FRAME_BYTES];
                pipe.read_exact(&mut pixels)?;
                Some(Arc::from(pixels))
            }
            _ => return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid phone frame")),
        };
        if let Ok(mut slot) = FRAME.write() {
            *slot = frame;
        }
    }
}

pub(crate) fn copy_to_screen(list: &HostList, views: &[crate::descriptor::RtvRecord]) {
    if !configured() || views.len() != 1 {
        return;
    }
    let view = &views[0];
    let Some(view_desc) = view.desc() else { return };
    if view_desc.ViewDimension != D3D12_RTV_DIMENSION_TEXTURE2D {
        return;
    }
    let Some(texture) = crate::resource::host_copy_made(view.resource) else { return };
    let desc = unsafe { texture.texture.GetDesc() };
    let mip = unsafe { view_desc.Anonymous.Texture2D.MipSlice };
    if mip >= u32::from(desc.MipLevels) || desc.Width.checked_shr(mip) != Some(u64::from(WIDTH))
        || desc.Height.checked_shr(mip) != Some(HEIGHT)
        || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1
    {
        return;
    }
    let format = match desc.Format {
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => desc.Format,
        _ => return,
    };
    let Some(host) = crate::host::host() else { return };
    let id = texture.texture.as_raw() as usize;
    static CANDIDATE: OnceLock<()> = OnceLock::new();
    CANDIDATE.get_or_init(|| tracing::info!(?format, mip, "phone media: found a phone-sized render target"));
    let (sample, opened, selected, tile) = {
        let mut state = HOME.lock().unwrap_or_else(|error| error.into_inner());
        let now = Instant::now();
        let home = state.current(now) && state.target == id;
        let sample = (!state.current(now) || home) && state.should_sample(id, now);
        (sample, home && state.opened, state.tile_focus(), home.then(|| state.tile.clone()).flatten())
    };
    if sample {
        capture(list, host, &texture.texture, id, mip, format);
        list.hold(Box::new(texture.clone()));
    }
    let frame = opened.then(|| FRAME.try_read().ok().and_then(|slot| slot.clone())).flatten();
    let (pixels, x, y, width, height, pitch) = if let Some(frame) = frame {
        (frame, 0, 0, WIDTH, HEIGHT, PITCH)
    } else if let Some(tile) = tile {
        (tile[selected].clone(), TILE_X, TILE_Y, TILE_WIDTH, TILE_HEIGHT, TILE_PITCH)
    } else {
        return;
    };
    let Some((upload, mapped)) = list.upload(host, pixels.len() as u64) else { return };
    unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), mapped, pixels.len()) };

    let [to_copy, from_copy] = barriers::around(
        &texture.texture, [mip, 1, 0, 1, 0, 1], barriers::LAYOUT_RENDER_TARGET, barriers::ACCESS_COPY_DEST,
    );
    barriers::record_textures(&list.list, std::slice::from_ref(&to_copy));
    unsafe {
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&upload),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: width,
                        Height: height,
                        Depth: 1,
                        RowPitch: pitch,
                    },
                },
            },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&texture.texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: mip },
        };
        list.list.CopyTextureRegion(&to, x, y, 0, &from, None);
    }
    barriers::record_textures(&list.list, std::slice::from_ref(&from_copy));
    list.hold(Box::new(texture));
}


const TILE_X: u32 = 156;
const TILE_Y: u32 = 673;
const TILE_WIDTH: u32 = 200;
const TILE_HEIGHT: u32 = 246;
const TILE_PITCH: u32 = 1024;
const SELECT: u32 = 0x04;
const BACK: u32 = 0x08;
const FULLSCREEN: u32 = 0x10;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;

#[derive(Default)]
struct Home {
    sampled: [Option<(usize, Instant)>; 8],
    seen: Option<Instant>,
    target: usize,
    focus: Option<usize>,
    tile: Option<[Arc<[u8]>; 3]>,
    last_buttons: u32,
    blocked: u32,
    selected: bool,
    opened: bool,
}

static HOME: Mutex<Home> = Mutex::new(Home {
    sampled: [None; 8],
    seen: None,
    target: 0,
    focus: None,
    tile: None,
    last_buttons: 0,
    blocked: 0,
    selected: false,
    opened: false,
});

impl Home {
    fn tile_focus(&self) -> usize {
        if self.selected { 2 } else if self.focus == Some(13) { 1 } else { 0 }
    }

    fn should_sample(&mut self, target: usize, now: Instant) -> bool {
        let slot = self.sampled.iter().position(|entry| entry.is_some_and(|(id, _)| id == target))
            .unwrap_or_else(|| self.sampled.iter().enumerate().min_by_key(|(_, entry)| entry.map(|(_, at)| at)).unwrap().0);
        let period = Duration::from_millis(if self.opened { 100 } else { 65 });
        if self.sampled[slot].is_some_and(|(id, at)| id == target && now.duration_since(at) < period) {
            return false;
        }
        self.sampled[slot] = Some((target, now));
        true
    }

    fn current(&self, now: Instant) -> bool {
        let timeout = Duration::from_millis(if self.opened { 850 } else { 350 });
        self.seen.is_some_and(|at| now.saturating_duration_since(at) < timeout)
    }

    fn set_opened(&mut self, opened: bool) {
        if self.opened == opened {
            return;
        }
        if let Ok(mut slot) = FRAME.write() {
            *slot = None;
        }
        self.opened = opened;
        if opened {
            EXIT_REQUESTED.store(false, Ordering::Release);
        }
        if let Some(player) = PLAYER.get() {
            let _ = player.send(u8::from(opened));
        }
    }

    fn input(&mut self, buttons: u32, now: Instant) -> u32 {
        let pressed = buttons & !self.last_buttons;
        self.last_buttons = buttons;
        self.blocked &= buttons;
        if !self.current(now) {
            self.selected = false;
            self.set_opened(false);
        } else if self.opened {
            self.blocked |= buttons & (SELECT | BACK | FULLSCREEN);
            if EXIT_REQUESTED.swap(false, Ordering::AcqRel) {
                self.selected = self.focus == Some(13);
                self.set_opened(false);
            } else if let Some(player) = PLAYER.get() {
                for (button, command) in [
                    (UP, 2), (DOWN, 3), (LEFT, 4), (RIGHT, 5), (SELECT, 6), (BACK, 7), (FULLSCREEN, 8),
                ] {
                    if pressed & button != 0 {
                        let _ = player.send(command);
                    }
                }
            }
        } else if self.selected {
            if pressed & SELECT != 0 {
                self.blocked |= buttons & (SELECT | BACK);
                self.set_opened(true);
            } else if pressed & (RIGHT | BACK) != 0 {
                self.blocked |= pressed & (RIGHT | BACK);
                self.selected = false;
            } else if pressed & UP != 0 {
                self.selected = false;
            } else {
                self.blocked |= buttons & DOWN;
                if pressed & LEFT != 0 { self.selected = false; }
            }
        } else if self.focus == Some(12) && pressed & RIGHT != 0 {
            self.selected = true;
            self.blocked |= buttons & SELECT;
        } else if self.focus == Some(13) && pressed & LEFT != 0 {
            self.selected = true;
            self.blocked |= buttons & (LEFT | SELECT);
        }
        buttons & !self.blocked
    }
}

pub fn filter_phone_pad(buttons: u32, left_x: f32, left_y: f32) -> (u32, bool) {
    if !configured() {
        return (buttons, false);
    }
    let mut state = HOME.lock().unwrap_or_else(|error| error.into_inner());
    let stick = if left_x.abs() > left_y.abs() && left_x.abs() > 0.55 {
        if left_x > 0.0 { RIGHT } else { LEFT }
    } else if left_y.abs() > 0.55 {
        if left_y > 0.0 { UP } else { DOWN }
    } else {
        0
    };
    let was_open = state.opened;
    let was_selected = state.selected;
    let result = state.input(buttons | stick, Instant::now()) & buttons;
    let advancing_from_reminders = state.focus == Some(12) && stick == RIGHT && state.selected;
    let returning_to_reminders = was_selected && !state.selected && stick == LEFT;
    let capture_stick = !was_open && !state.opened && (was_selected || state.selected)
        && !advancing_from_reminders && !returning_to_reminders;
    (result, capture_stick)
}

pub(crate) struct Sample {
    buffer: ID3D12Resource,
    target: usize,
}

fn capture(list: &HostList, host: &crate::host::Host, texture: &ID3D12Resource, target: usize, mip: u32, format: DXGI_FORMAT) {
    let mut resource = None;
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: SAMPLE_BYTES as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    if unsafe { host.device.CreateCommittedResource(
        &props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut resource,
    ) }.is_err() {
        return;
    }
    let Some(buffer): Option<ID3D12Resource> = resource else { return };
    let [before, after] = barriers::around(
        texture, [mip, 1, 0, 1, 0, 1], barriers::LAYOUT_RENDER_TARGET, barriers::ACCESS_COPY_SOURCE,
    );
    barriers::record_textures(&list.list, std::slice::from_ref(&before));
    unsafe {
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: mip },
        };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: WIDTH,
                        Height: SAMPLE_HEIGHT,
                        Depth: 1,
                        RowPitch: PITCH,
                    },
                },
            },
        };
        let window = D3D12_BOX { left: 0, top: SAMPLE_TOP, front: 0, right: WIDTH,
            bottom: SAMPLE_TOP + SAMPLE_HEIGHT, back: 1 };
        list.list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&window));
    }
    barriers::record_textures(&list.list, std::slice::from_ref(&after));
    list.hold(Box::new(buffer.clone()));
    list.defer_phone_sample(Sample { buffer, target });
}

impl Sample {
    pub(crate) fn land(self) {
        let mut data = std::ptr::null_mut();
        let read = D3D12_RANGE { Begin: 0, End: SAMPLE_BYTES };
        if unsafe { self.buffer.Map(0, Some(&read), Some(&mut data)) }.is_err() || data.is_null() {
            return;
        }
        let pixels = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), SAMPLE_BYTES) };
        static FIRST: OnceLock<()> = OnceLock::new();
        FIRST.get_or_init(|| tracing::info!("phone media: GPU sample completed"));
        if is_home(pixels) {
            static MATCH: OnceLock<()> = OnceLock::new();
            MATCH.get_or_init(|| tracing::info!("phone media: recognized the phone home screen"));
            let focus = home_focus(pixels);

            let mut state = HOME.lock().unwrap_or_else(|error| error.into_inner());
            state.target = self.target;
            state.seen = Some(Instant::now());
            state.focus = focus;
            if !state.opened || state.tile.is_none() {
                state.tile = Some([draw_tile(pixels, 0), draw_tile(pixels, 1), draw_tile(pixels, 2)]);
            }
            drop(state);
            start_player();
        }
        unsafe { self.buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
    }
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> &[u8] {
    let start = ((y - SAMPLE_TOP) * PITCH + x * 4) as usize;
    &pixels[start..start + 4]
}

fn linear(byte: u8) -> f32 {
    let value = f32::from(byte) / 255.0;
    if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
}

fn is_home(pixels: &[u8]) -> bool {
    let green = matching_pixels(pixels, 432, 353, |rgb| {
        linear(rgb[1]) > linear(rgb[0]) * 1.4 + 0.02
            && linear(rgb[1]) > linear(rgb[2]) * 1.15
    });
    green >= 3 && matching_pixels(pixels, 204, 577, |rgb| {
        linear(rgb[0]) > linear(rgb[1]) * 1.7 + 0.04
            && linear(rgb[0]) > linear(rgb[2]) * 1.7 + 0.04
    }) >= 3
}

fn matching_pixels(pixels: &[u8], x: u32, y: u32, color: impl Fn(&[u8]) -> bool) -> usize {
    let mut matches = 0;
    for row in (y - 12 ..= y + 12).step_by(4) {
        for column in (x - 12 ..= x + 12).step_by(4) {
            matches += usize::from(color(pixel(pixels, column, row)));
        }
    }
    matches
}

fn home_focus(pixels: &[u8]) -> Option<usize> {
    let columns = [99.5, 203.7, 307.9, 412.1];
    let rows = [373.0, 490.5, 608.0, 725.5];
    let mut best = (10.0, None);
    for cell in 0..14 {
        let (cx, cy) = (columns[cell % 4], rows[cell / 4]);
        let mut score = 0.0;
        for step in 0..24 {
            let (dy, dx) = ((step as f32 + 0.5) * std::f32::consts::TAU / 24.0).sin_cos();
            let brightness = |rx, ry| {
                let rgb = pixel(pixels, (cx + dx * rx) as u32, (cy + dy * ry) as u32);
                linear(rgb[0].min(rgb[1]).min(rgb[2]))
            };
            let ring = brightness(41.8, 46.8).max(brightness(43.5, 48.8)).max(brightness(45.2, 50.8));
            let delta = ring - brightness(52.0, 58.2);
            if ring > 0.36 && delta > 0.08 {
                score += 1.0 + delta;
            }
        }
        if score > best.0 {
            best = (score, Some(cell));
        }
    }
    best.1
}

fn draw_tile(pixels: &[u8], focus: usize) -> Arc<[u8]> {
    const LABEL: [[u8; 7]; 7] = [
        [17, 17, 10, 4, 4, 4, 4], [0, 0, 14, 17, 17, 17, 14],
        [0, 0, 17, 17, 17, 19, 13], [31, 4, 4, 4, 4, 4, 4],
        [0, 0, 17, 17, 17, 19, 13], [16, 16, 30, 17, 17, 17, 30],
        [0, 0, 14, 17, 31, 16, 15],
    ];
    let mut tile = vec![0; (TILE_PITCH * TILE_HEIGHT) as usize];
    for y in 0..TILE_HEIGHT {
        for x in 0..TILE_WIDTH {
            let (px, py) = (TILE_X + x, TILE_Y + y);
            let settings = px >= 256;
            let dx = px as f32 + 0.5 - if settings { 308.0 } else { 204.0 };
            let dy = py as f32 + 0.5 - 725.5;
            let radius = ((dx / 39.0).powi(2) + (dy / 44.0).powi(2)).sqrt();
            let badge_x = (dx.abs() - 23.0).max(0.0);
            let badge_y = (dy.abs() - 12.0).max(0.0);
            let color = if focus == 2 && (202..310).contains(&px) && (872..902).contains(&py) {
                let ink = (215..297).contains(&px) && (880..894).contains(&py) && {
                    let column = (px - 215) / 2;
                    let row = ((py - 880) / 2) as usize;
                    column % 6 < 5 && LABEL[(column / 6) as usize][row] & (16 >> (column % 6)) != 0
                };
                if ink { &[250, 250, 250, 255] } else { pixel(pixels, px, 864) }
            } else if ((settings && focus == 1) || (!settings && focus == 2)) && (1.05..1.16).contains(&radius) {
                &[255, 255, 255, 255]
            } else if settings && radius < 0.99 {
                pixel(pixels, px - 104, py)
            } else if !settings && (-8.0..15.0).contains(&dx) && dy.abs() < (15.0 - dx) * 0.52 {
                &[255, 255, 255, 255]
            } else if !settings && badge_x * badge_x + badge_y * badge_y < 81.0 {
                &[232, 0, 37, 255]
            } else if !settings && radius < 1.0 {
                &[250, 248, 247, 255]
            } else if !settings && radius < 1.2 {
                pixel(pixels, px + 104, py)
            } else {
                pixel(pixels, px, py)
            };
            let offset = (y * TILE_PITCH + x * 4) as usize;
            tile[offset..offset + 4].copy_from_slice(color);
        }
    }
    tile.into()
}
