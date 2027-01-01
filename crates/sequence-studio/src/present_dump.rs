//! `SQ_PRESENT_DUMP=<dir>`: what the window really presented, for the capture-vs-export test (no Screen Recording needed).
//! After each present during playback the viewer region of the presented surface texture (the final window picture, UI
//! and viewer composed, copied just before `present`) is copied into a staging buffer from a small ring; a worker thread
//! maps it, box-downscales it to 160x90 gray8 and keeps it. Nothing waits for the GPU on the render thread: with the ring
//! full the frame is not dumped (counted). `finish` writes `frames.gray`, `frames.csv` (index, seq, source_frame, host_ns,
//! display_ns from the glass clock) and `meta.json` in the layout `scripts/q1-match.py` reads. Unset: no cost at all.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The frames, also after a panic on the other thread: a poisoned lock still holds the frames written so far, and the dump
/// is a measurement aid that must not take the app down.
fn locked(frames: &Frames) -> std::sync::MutexGuard<'_, Vec<Vec<u8>>> {
    frames.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub const W: usize = 160;
pub const H: usize = 90;
const RING: usize = 4;

struct Slot {
    buffer: wgpu::Buffer,
    free: AtomicBool,
}

struct Job {
    slot: usize,
    size: (u32, u32),
    padded_row: u32,
    bgra: bool,
}

type Frames = Arc<Mutex<Vec<Vec<u8>>>>;

pub struct PresentDump {
    dir: std::path::PathBuf,
    began: Instant,
    ring: Vec<Arc<Slot>>,
    capacity: u64,
    tx: Option<Sender<Job>>,
    frames: Frames,
    submitted: usize,
    missed: usize,
    /// (ticket, seq, source frame, host time since start in ns)
    rows: Vec<(usize, u64, i64, i64)>,
    glass: HashMap<u64, i64>,
    worker: Option<std::thread::JoinHandle<()>>,
    marks: Vec<(String, i64)>,
    /// Captured frames whose picture a later shape covered (see `covered`).
    covered: usize,
}

/// Whether a filled shape drawn after the video quad covers the whole picture: a dialog's scrim or a sheet. The dumped
/// region is then the picture seen through that shape, not the picture (a 0.55 scrim reads as "0.45x as bright").
pub fn covered(list: &sq_draw::draw_list::DrawList) -> bool {
    cover_of(list).is_some()
}

/// The topmost such shape (see `covered`).
pub fn cover_of(list: &sq_draw::draw_list::DrawList) -> Option<&sq_draw::draw_list::DrawQuad> {
    use sq_draw::draw_list::QuadKind;
    let quads = list.quads();
    let i = quads.iter().position(|q| q.kind == QuadKind::Video)?;
    let v = quads[i].rect;
    quads[i + 1..].iter().rev().find(|q| {
        let r = q.rect;
        q.kind == QuadKind::Shape
            && q.stroke == 0.0
            && q.color.a > 0.0
            && r.x <= v.x + 1.0
            && r.y <= v.y + 1.0
            && r.x + r.w >= v.x + v.w - 1.0
            && r.y + r.h >= v.y + v.h - 1.0
    })
}

impl PresentDump {
    /// Opens the directory named by `SQ_PRESENT_DUMP`; `None` when unset or not creatable.
    pub fn from_env() -> Option<PresentDump> {
        let dir = std::env::var_os("SQ_PRESENT_DUMP").filter(|p| !p.is_empty())?;
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).ok()?;
        Some(PresentDump {
            dir,
            began: Instant::now(),
            ring: Vec::new(),
            capacity: 0,
            tx: None,
            frames: Arc::default(),
            submitted: 0,
            missed: 0,
            rows: Vec::new(),
            glass: HashMap::new(),
            worker: None,
            marks: Vec::new(),
            covered: 0,
        })
    }

    /// Counts a captured frame whose picture was covered by the UI (`covered`); the first one is reported on stderr.
    pub fn note_cover(&mut self, cover: &sq_draw::draw_list::DrawQuad) {
        if self.covered == 0 {
            let (r, c) = (cover.rect, cover.color);
            sq_os::errln!(
                "present dump: a dialog or sheet covers the picture; these frames are not the picture (shape {}x{} at {},{}, color {:.2} {:.2} {:.2} alpha {:.2})",
                r.w,
                r.h,
                r.x,
                r.y,
                c.r,
                c.g,
                c.b,
                c.a
            );
        }
        self.covered += 1;
    }

    /// Copies `rect` (x, y, w, h in surface pixels) of `texture` into a free ring buffer, before the frame is presented.
    /// Returns the ticket to label with `label` once the present's sequence number is known.
    pub fn capture(&mut self, gpu: &sq_gpu::gpu::Gpu, texture: &wgpu::Texture, rect: [f32; 4]) -> Option<usize> {
        let bgra = match texture.format() {
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => true,
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => false,
            _ => return None,
        };
        if !texture.usage().contains(wgpu::TextureUsages::COPY_SRC) {
            return None;
        }
        let (tw, th) = (texture.width(), texture.height());
        let x = (rect[0].max(0.0) as u32).min(tw.saturating_sub(1));
        let y = (rect[1].max(0.0) as u32).min(th.saturating_sub(1));
        let w = (rect[2].max(1.0) as u32).min(tw - x);
        let h = (rect[3].max(1.0) as u32).min(th - y);
        let padded_row = (w * 4).div_ceil(256) * 256;
        let need = u64::from(padded_row) * u64::from(h);
        if need > self.capacity {
            // Bigger than the ring: rebuild it (only when the viewer grows; the worker keeps its own handles).
            self.start_worker(gpu, need);
        }
        let slot = self.ring.iter().position(|s| s.free.load(Ordering::Acquire));
        let Some(slot) = slot else {
            self.missed += 1;
            return None;
        };
        self.ring[slot].free.store(false, Ordering::Release);
        let mut enc =
            gpu.device().create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("present dump") });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.ring[slot].buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        gpu.queue().submit([enc.finish()]);
        let ticket = self.submitted;
        self.submitted += 1;
        let _ = self.tx.as_ref()?.send(Job { slot, size: (w, h), padded_row, bgra });
        Some(ticket)
    }

    fn start_worker(&mut self, gpu: &sq_gpu::gpu::Gpu, capacity: u64) {
        // Stop the old worker first (it finishes its queue), then build a ring of the new size.
        self.tx = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        self.capacity = capacity;
        self.ring = (0..RING)
            .map(|_| {
                Arc::new(Slot {
                    buffer: gpu.device().create_buffer(&wgpu::BufferDescriptor {
                        label: Some("present dump staging"),
                        size: capacity,
                        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                        mapped_at_creation: false,
                    }),
                    free: AtomicBool::new(true),
                })
            })
            .collect();
        let (tx, rx) = channel::<Job>();
        self.tx = Some(tx);
        let (ring, frames, device) = (self.ring.clone(), Arc::clone(&self.frames), gpu.device().clone());
        self.worker = Some(std::thread::spawn(move || {
            for job in rx {
                let slot = &ring[job.slot];
                let (mt, mr) = channel();
                slot.buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                    let _ = mt.send(r);
                });
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
                if matches!(mr.recv(), Ok(Ok(()))) {
                    let gray = match slot.buffer.slice(..).get_mapped_range() {
                        Ok(data) => downscale(&data, job.size, job.padded_row as usize, job.bgra),
                        Err(_) => vec![0; W * H],
                    };
                    slot.buffer.unmap();
                    locked(&frames).push(gray);
                } else {
                    locked(&frames).push(vec![0; W * H]);
                }
                slot.free.store(true, Ordering::Release);
            }
        }));
    }

    /// Present `seq` showed timeline frame `source_frame`; `ticket` came from `capture`.
    pub fn label(&mut self, ticket: usize, seq: u64, source_frame: i64) {
        self.rows.push((ticket, seq, source_frame, self.began.elapsed().as_nanos() as i64));
    }

    /// A `mark <name>` line of the drive script (`pN-start`, `pN-end` bound a play for `q1-split-dump.py`).
    pub fn mark(&mut self, name: &str) {
        self.marks.push((name.to_string(), self.began.elapsed().as_nanos() as i64));
    }

    /// Present `seq` reached the glass at `at`.
    pub fn glass(&mut self, seq: u64, at: Instant) {
        self.glass.insert(seq, at.saturating_duration_since(self.began).as_nanos() as i64);
    }

    /// Writes the files: only frames whose glass time is known (the last presents may have none).
    pub fn finish(&mut self) {
        self.tx = None;
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        if self.rows.is_empty() {
            return;
        }
        let frames = std::mem::take(&mut *locked(&self.frames));
        let mut gray = Vec::new();
        let mut csv = String::from("index,seq,source_frame,host_ns,display_ns\n");
        let mut n = 0;
        for (ticket, seq, src, host) in std::mem::take(&mut self.rows) {
            let (Some(f), Some(g)) = (frames.get(ticket), self.glass.get(&seq)) else { continue };
            gray.extend_from_slice(f);
            csv.push_str(&format!("{n},{seq},{src},{host},{g}\n"));
            n += 1;
        }
        let marks: String = self.marks.iter().fold(String::from("name,host_ns\n"), |a, (n, t)| format!("{a}{n},{t}\n"));
        let _ = std::fs::write(self.dir.join("marks.csv"), marks);
        let _ = std::fs::write(self.dir.join("frames.gray"), gray);
        let _ = std::fs::write(self.dir.join("frames.csv"), csv);
        let _ = std::fs::write(
            self.dir.join("meta.json"),
            format!("{{\"w\":{W},\"h\":{H},\"frames\":{n},\"missed\":{},\"covered\":{}}}\n", self.missed, self.covered),
        );
        sq_os::errln!(
            "present dump: {n} frames, {} missed (ring full), {} covered by a dialog or sheet in {}",
            self.missed,
            self.covered,
            self.dir.display()
        );
    }
}

impl Drop for PresentDump {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Box average of the region down to `W`x`H`, as BT.601 luma.
fn downscale(data: &[u8], (w, h): (u32, u32), row: usize, bgra: bool) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0u8; W * H];
    for oy in 0..H {
        let (y0, y1) = (oy * h / H, ((oy + 1) * h / H).max(oy * h / H + 1).min(h));
        for ox in 0..W {
            let (x0, x1) = (ox * w / W, ((ox + 1) * w / W).max(ox * w / W + 1).min(w));
            let mut sum = 0u64;
            let mut count = 0u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = &data[y * row + x * 4..y * row + x * 4 + 4];
                    let (r, g, b) = if bgra { (p[2], p[1], p[0]) } else { (p[0], p[1], p[2]) };
                    sum += (299 * u64::from(r) + 587 * u64::from(g) + 114 * u64::from(b)) / 1000;
                    count += 1;
                }
            }
            out[oy * W + ox] = (sum / count.max(1)) as u8;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_region_downscales_to_its_gray_and_padding_is_skipped() {
        let (w, h) = (320u32, 180u32);
        let row = 1280 + 256; // padded
        let mut data = vec![0u8; row * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                data[y * row + x * 4..y * row + x * 4 + 4].copy_from_slice(&[100, 100, 100, 255]);
            }
        }
        let g = downscale(&data, (w, h), row, true);
        assert_eq!(g.len(), W * H);
        assert!(g.iter().all(|&v| (99..=100).contains(&v)));
    }

    #[test]
    fn a_scrim_over_the_picture_is_a_cover_and_marks_on_it_are_not() {
        use sq_draw::draw_list::{Color, DrawList, Rect};
        let picture = Rect { x: 100.0, y: 50.0, w: 640.0, h: 360.0 };
        let window = Rect { x: 0.0, y: 0.0, w: 1280.0, h: 800.0 };
        let mut plain = DrawList::new(1280.0, 800.0);
        plain.fill(window, Color::new(0.1, 0.1, 0.1, 1.0), 0.0); // the panel under the picture
        plain.video(picture, [0.0, 0.0, 1.0, 1.0]);
        plain.fill(Rect { x: 110.0, y: 60.0, w: 80.0, h: 20.0 }, Color::new(0.0, 0.0, 0.0, 0.6), 4.0); // a badge
        plain.stroke(picture, Color::WHITE, 1.0, 0.0); // a frame line around it
        assert!(!covered(&plain));
        let mut dialog = plain.clone();
        dialog.fill(window, Color::new(0.0, 0.0, 0.0, 0.55), 0.0);
        assert!(covered(&dialog));
        assert!(!covered(&DrawList::new(1280.0, 800.0)), "no picture, no cover");
    }

    #[test]
    fn a_small_region_still_fills_every_output_pixel() {
        let data = vec![200u8; 256 * 10];
        let g = downscale(&data, (10, 10), 256, false);
        assert!(g.iter().all(|&v| v >= 199));
    }
}
