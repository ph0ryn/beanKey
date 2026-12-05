//! Fixed-asset integration tests for the converter.
//!
//! Every case lives in a submodule here so the crate links and builds a single
//! integration test binary instead of one per file. Asset paths keep resolving
//! through `CARGO_MANIFEST_DIR`, and each submodule keeps its own helpers.

mod conversion_result_assets;
mod conversion_session_assets;
mod dictionary_binary_assets;
mod dictionary_lookup_assets;
mod dictionary_store_assets;
mod emoji_assets;
mod foreign_completion;
mod foreign_prediction_assets;
mod input_prediction_assets;
mod input_table_equivalence;
mod learning_memory_assets;
mod ngram_assets;
mod normal_conversion_assets;
mod post_composition_prediction_assets;
mod special_candidates;
mod typography_assets;
mod user_dictionary_assets;
mod zenz_constraint_assets;
mod zenz_prediction_assets;
