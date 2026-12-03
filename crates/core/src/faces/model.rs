//! The two neural networks, run on the CPU with `tract` (pure Rust):
//! - YuNet finds faces and five landmarks (eyes, nose, mouth corners);
//! - SFace turns an aligned 112×112 face into a 128-number "faceprint".
//!   Two faceprints of the same person point the same way (cosine similarity).
//!
//! Both come from OpenCV's model zoo (YuNet: MIT, SFace: Apache-2.0) and are
//! fetched by `scripts/fetch-models.sh`, not stored in the repository.

use anyhow::{bail, Context, Result};
use image::{imageops::FilterType, RgbImage};
use std::path::{Path, PathBuf};
use tract_onnx::prelude::*;

pub const DETECTOR_FILE: &str = "face_detection_yunet_2023mar.onnx";
pub const RECOGNIZER_FILE: &str = "face_recognition_sface_2021dec.onnx";
/// Detector input (the model has a fixed size).
const DET: usize = 640;
/// Below this the detector is mostly guessing.
const MIN_SCORE: f32 = 0.75;
const NMS_IOU: f32 = 0.3;

type Plan = TypedRunnableModel<TypedModel>;

pub struct FaceModels {
    det: Plan,
    rec: Plan,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Detection {
    /// Box in image pixels.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub score: f32,
    /// Right eye, left eye, nose tip, right and left mouth corner (image pixels).
    pub landmarks: [[f32; 2]; 5],
}

/// Where the model files are: `$PJ_PHOTOS_MODELS`, next to the app
/// (`../Resources/models` in a macOS bundle, `models/` beside a binary), or
/// `<data dir>/models`.
pub fn locate(data_dir: &Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::env::var_os("PJ_PHOTOS_MODELS").map(PathBuf::from).into_iter().collect();
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        candidates.push(exe_dir.join("../Resources/models"));
        candidates.push(exe_dir.join("models"));
    }
    candidates.push(data_dir.join("models"));
    candidates.into_iter().find(|d| d.join(DETECTOR_FILE).is_file() && d.join(RECOGNIZER_FILE).is_file())
}

impl FaceModels {
    pub fn load(dir: &Path) -> Result<Self> {
        let load = |file: &str, shape: [usize; 4]| -> Result<Plan> {
            let path = dir.join(file);
            tract_onnx::onnx()
                .model_for_path(&path)
                .with_context(|| format!("loading {}", path.display()))?
                .with_input_fact(0, f32::fact(shape).into())?
                .into_optimized()?
                .into_runnable()
                .with_context(|| format!("preparing {}", path.display()))
        };
        Ok(Self { det: load(DETECTOR_FILE, [1, 3, DET, DET])?, rec: load(RECOGNIZER_FILE, [1, 3, 112, 112])? })
    }

    /// Faces in `img`, best first.
    pub fn detect(&self, img: &RgbImage) -> Result<Vec<Detection>> {
        let (w, h) = img.dimensions();
        if w == 0 || h == 0 {
            bail!("empty image");
        }
        let scale = DET as f32 / w.max(h) as f32;
        let (nw, nh) = (((w as f32 * scale).round() as u32).clamp(1, DET as u32), ((h as f32 * scale).round() as u32).clamp(1, DET as u32));
        let small = image::imageops::resize(img, nw, nh, FilterType::Triangle);
        // BGR, 0–255, NCHW; the rest of the square stays black.
        let mut input = tract_ndarray::Array4::<f32>::zeros((1, 3, DET, DET));
        for (x, y, p) in small.enumerate_pixels() {
            let (x, y) = (x as usize, y as usize);
            input[[0, 0, y, x]] = p[2] as f32;
            input[[0, 1, y, x]] = p[1] as f32;
            input[[0, 2, y, x]] = p[0] as f32;
        }
        let out = self.det.run(tvec!(Tensor::from(input).into()))?;
        if out.len() != 12 {
            bail!("unexpected detector outputs ({})", out.len());
        }

        let mut found = Vec::new();
        for (k, stride) in [8usize, 16, 32].into_iter().enumerate() {
            let cls = out[k].as_slice::<f32>()?;
            let obj = out[3 + k].as_slice::<f32>()?;
            let bbox = out[6 + k].as_slice::<f32>()?;
            let kps = out[9 + k].as_slice::<f32>()?;
            let cols = DET / stride;
            let s = stride as f32;
            for i in 0..cls.len() {
                let score = (cls[i].clamp(0.0, 1.0) * obj[i].clamp(0.0, 1.0)).sqrt();
                if score < MIN_SCORE {
                    continue;
                }
                let (r, c) = ((i / cols) as f32, (i % cols) as f32);
                let b = &bbox[i * 4..i * 4 + 4];
                let (cx, cy, bw, bh) = ((c + b[0]) * s, (r + b[1]) * s, b[2].exp() * s, b[3].exp() * s);
                let mut landmarks = [[0f32; 2]; 5];
                for (j, l) in landmarks.iter_mut().enumerate() {
                    *l = [(kps[i * 10 + 2 * j] + c) * s / scale, (kps[i * 10 + 2 * j + 1] + r) * s / scale];
                }
                found.push(Detection {
                    x: (cx - bw / 2.0) / scale,
                    y: (cy - bh / 2.0) / scale,
                    w: bw / scale,
                    h: bh / scale,
                    score,
                    landmarks,
                });
            }
        }
        Ok(nms(found))
    }

    /// The unit-length faceprint of one detected face.
    pub fn embed(&self, img: &RgbImage, face: &Detection) -> Result<Vec<f32>> {
        let aligned = super::align::align(img, &face.landmarks);
        // RGB, 0–255, NCHW.
        let mut input = tract_ndarray::Array4::<f32>::zeros((1, 3, 112, 112));
        for (x, y, p) in aligned.enumerate_pixels() {
            for ch in 0..3 {
                input[[0, ch, y as usize, x as usize]] = p[ch] as f32;
            }
        }
        let out = self.rec.run(tvec!(Tensor::from(input).into()))?;
        let mut v = out[0].as_slice::<f32>()?.to_vec();
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm.is_nan() || norm <= 0.0 {
            bail!("empty faceprint");
        }
        v.iter_mut().for_each(|x| *x /= norm);
        Ok(v)
    }
}

fn iou(a: &Detection, b: &Detection) -> f32 {
    let (x1, y1) = (a.x.max(b.x), a.y.max(b.y));
    let (x2, y2) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    let inter = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
    inter / (a.w * a.h + b.w * b.h - inter).max(1e-6)
}

fn nms(mut v: Vec<Detection>) -> Vec<Detection> {
    v.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut keep: Vec<Detection> = Vec::new();
    for d in v {
        if keep.iter().all(|k| iou(k, &d) < NMS_IOU) {
            keep.push(d);
        }
    }
    keep
}
