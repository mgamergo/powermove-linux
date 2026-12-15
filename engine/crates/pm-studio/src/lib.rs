//! Studio: Powermove's product-shot renderer (docs/3d-studio-redesign.md).
//!
//! Phase 0 renders every tier with one GPU path tracer:
//! - **Live**: one sample per pixel per frame, denoised (dragging, playback).
//! - **Refine**: keeps accumulating while nothing changes (paused).
//! - **Final**: adaptive bounded quality rendering (export, agent frames).

pub mod bvh;
pub mod corpus;
pub mod displacement;
pub mod environment;
pub mod film;
pub mod geometry;
pub mod gpu;
pub mod math;
pub mod mesh;
pub mod nature;
#[cfg(feature = "oidn")]
pub mod oidn;
pub mod packing;
pub mod sampling;
pub mod scatter;
pub mod scene;
pub mod terrain;
pub mod validation;

mod parallel;
