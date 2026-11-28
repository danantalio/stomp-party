use crate::{
    CameraDescriptor, CameraIntrinsics, ColorFrame, ConnectionState, DepthError, DepthFrame,
    DepthSource, DriverKind, StreamConfig,
};
use crossbeam_channel::{bounded, Sender};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::Instant;

const MAGIC: &[u8; 8] = b"DCLIP001";
const VERSION: u32 = 1;

/// Non-blocking `.depthclip` binary recorder writing frames on a background thread.
pub struct DepthRecorder {
    tx: Option<Sender<DepthFrame>>,
    worker: Option<JoinHandle<Result<u64, DepthError>>>,
    path: PathBuf,
}

impl DepthRecorder {
    pub fn start(path: PathBuf, intrinsics: CameraIntrinsics) -> Result<Self, DepthError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let tmp_path = path.with_extension("depthclip.tmp");
        let file = File::create(&tmp_path)?;
        let mut writer = BufWriter::new(file);
        write_header(&mut writer, &intrinsics)?;

        let (tx, rx) = bounded::<DepthFrame>(32);
        let final_path = path.clone();
        let worker = thread::Builder::new()
            .name("depthclip-recorder".into())
            .spawn(move || -> Result<u64, DepthError> {
                let mut count = 0_u64;
                while let Ok(frame) = rx.recv() {
                    write_frame(&mut writer, &frame)?;
                    count += 1;
                }
                writer.flush()?;
                drop(writer);
                std::fs::rename(&tmp_path, &final_path)?;
                tracing::info!(frames = count, path = %final_path.display(), "Finalized .depthclip recording");
                Ok(count)
            })?;

        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
            path,
        })
    }

    /// Enqueue a depth frame for writing without blocking the caller; drops if queue is full.
    pub fn push_frame(&self, frame: &DepthFrame) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(frame.clone());
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Flush remaining queued frames, atomically finalize the `.depthclip` file, and return frame count.
    pub fn finish(mut self) -> Result<u64, DepthError> {
        self.tx.take();
        if let Some(handle) = self.worker.take() {
            handle
                .join()
                .map_err(|_| DepthError::Hardware("recorder thread panicked".into()))?
        } else {
            Ok(0)
        }
    }
}

impl Drop for DepthRecorder {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Looping `.depthclip` playback driver implementing `DepthSource`.
pub struct RecordedDepthDriver {
    descriptor: CameraDescriptor,
    frames: Vec<DepthFrame>,
    running: bool,
    cursor: usize,
    paced: bool,
    last_emit: Instant,
    fps: u32,
}

impl RecordedDepthDriver {
    pub fn open(path: &Path) -> Result<Self, DepthError> {
        let file = File::open(path)?;
        let mut reader = BufReader::new(file);
        let intrinsics = read_header(&mut reader)?;
        let mut frames = Vec::new();
        while let Some(frame) = read_frame(&mut reader, intrinsics)? {
            frames.push(frame);
        }
        if frames.is_empty() {
            return Err(DepthError::CorruptClip(
                "recording contains zero frames".into(),
            ));
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("clip.depthclip");
        Ok(Self {
            descriptor: CameraDescriptor {
                id: format!("recorded:{}", path.display()),
                name: format!("Recorded Clip ({name}, {} frames)", frames.len()),
                driver_kind: DriverKind::Recorded,
            },
            frames,
            running: false,
            cursor: 0,
            paced: true,
            last_emit: Instant::now(),
            fps: 60,
        })
    }

    pub fn set_paced(&mut self, paced: bool) {
        self.paced = paced;
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }
}

impl DepthSource for RecordedDepthDriver {
    fn descriptor(&self) -> &CameraDescriptor {
        &self.descriptor
    }

    fn connection_state(&self) -> ConnectionState {
        if self.running {
            ConnectionState::Connected
        } else {
            ConnectionState::Disconnected
        }
    }

    fn start(&mut self, config: StreamConfig) -> Result<(), DepthError> {
        self.fps = config.fps.max(1);
        self.running = true;
        self.cursor = 0;
        self.last_emit = Instant::now();
        Ok(())
    }

    fn set_color_enabled(&mut self, _enabled: bool) {}

    fn try_next_depth_frame(&mut self) -> Option<DepthFrame> {
        if !self.running || self.frames.is_empty() {
            return None;
        }
        if self.paced {
            let interval_us = 1_000_000_u128 / self.fps as u128;
            if self.cursor > 0 && self.last_emit.elapsed().as_micros() < interval_us {
                return None;
            }
            self.last_emit = Instant::now();
        }
        let frame = self.frames[self.cursor % self.frames.len()].clone();
        self.cursor = (self.cursor + 1) % self.frames.len();
        Some(frame)
    }

    fn try_next_color_frame(&mut self) -> Option<ColorFrame> {
        None
    }

    fn stop(&mut self) {
        self.running = false;
    }
}

fn write_header<W: Write>(w: &mut W, intr: &CameraIntrinsics) -> Result<(), DepthError> {
    w.write_all(MAGIC)?;
    w.write_all(&VERSION.to_le_bytes())?;
    w.write_all(&intr.fx.to_le_bytes())?;
    w.write_all(&intr.fy.to_le_bytes())?;
    w.write_all(&intr.cx.to_le_bytes())?;
    w.write_all(&intr.cy.to_le_bytes())?;
    w.write_all(&intr.width.to_le_bytes())?;
    w.write_all(&intr.height.to_le_bytes())?;
    Ok(())
}

fn read_header<R: Read>(r: &mut R) -> Result<CameraIntrinsics, DepthError> {
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Err(DepthError::CorruptClip("invalid magic header".into()));
    }
    let version = read_u32(r)?;
    if version != VERSION {
        return Err(DepthError::CorruptClip(format!(
            "unsupported depthclip version {version}"
        )));
    }
    Ok(CameraIntrinsics {
        fx: read_f32(r)?,
        fy: read_f32(r)?,
        cx: read_f32(r)?,
        cy: read_f32(r)?,
        width: read_u32(r)?,
        height: read_u32(r)?,
    })
}

fn write_frame<W: Write>(w: &mut W, frame: &DepthFrame) -> Result<(), DepthError> {
    w.write_all(&frame.timestamp_ms.to_le_bytes())?;
    w.write_all(&frame.width.to_le_bytes())?;
    w.write_all(&frame.height.to_le_bytes())?;
    let mut bytes = Vec::with_capacity(frame.data_mm.len() * 2);
    for &px in &frame.data_mm {
        bytes.extend_from_slice(&px.to_le_bytes());
    }
    w.write_all(&bytes)?;
    Ok(())
}

fn read_frame<R: Read>(
    r: &mut R,
    intrinsics: CameraIntrinsics,
) -> Result<Option<DepthFrame>, DepthError> {
    let mut ts_buf = [0u8; 8];
    match r.read_exact(&mut ts_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(DepthError::Io(e)),
    }
    let timestamp_ms = u64::from_le_bytes(ts_buf);
    let width = read_u32(r)?;
    let height = read_u32(r)?;
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| DepthError::CorruptClip("frame dimension overflow".into()))?;
    let mut raw = vec![0u8; pixel_count * 2];
    r.read_exact(&mut raw)?;
    let mut data_mm = Vec::with_capacity(pixel_count);
    for chunk in raw.chunks_exact(2) {
        data_mm.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    Ok(Some(DepthFrame {
        width,
        height,
        data_mm,
        timestamp_ms,
        intrinsics,
    }))
}

fn read_u32<R: Read>(r: &mut R) -> Result<u32, DepthError> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_f32<R: Read>(r: &mut R) -> Result<f32, DepthError> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(f32::from_le_bytes(b))
}
