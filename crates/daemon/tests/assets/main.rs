//! Fixed-asset integration tests for the daemon.
//!
//! Every case lives in a submodule here so the crate links and builds a single
//! integration test binary instead of one per file. Asset paths keep resolving
//! through `CARGO_MANIFEST_DIR`, and each submodule keeps its own helpers.

mod config;
mod engine_assets;
mod models_assets;
mod server_assets;
mod zenz_model_assets;
