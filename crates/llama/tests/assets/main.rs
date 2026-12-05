//! Fixed-asset integration tests for the llama binding.
//!
//! Both suites live in submodules here so the crate links the native model
//! library once and builds a single integration test binary. Downloaded models
//! resolve to the OS default models directory unless the environment overrides
//! it, and each submodule keeps its own helpers.

mod cache_assets;
mod model_assets;
