use std::sync::OnceLock;

use color_eyre::eyre::{eyre, Result, WrapErr};
use ort::{ep, session::Session};

const DEFAULT_ONNX_RUNTIME_PATH: &str = "/opt/onnxruntime-gpu/lib/libonnxruntime.so";
static INITIALIZATION: OnceLock<Result<(), String>> = OnceLock::new();

fn initialize() -> Result<()> {
    let result = INITIALIZATION.get_or_init(|| {
        let runtime_path = std::env::var("NEXDESK_ONNXRUNTIME_PATH")
            .unwrap_or_else(|_| DEFAULT_ONNX_RUNTIME_PATH.to_owned());
        ort::init_from(&runtime_path)
            .map_err(|error| format!("failed to load ONNX Runtime from {runtime_path}: {error}"))?
            .commit();
        Ok(())
    });
    result.clone().map_err(|error| eyre!(error))
}

pub fn session(model: &[u8]) -> Result<Session> {
    initialize()?;
    Session::builder()?
        .with_execution_providers([ep::CUDA::default().build().error_on_failure()])
        .map_err(|error| eyre!(error.to_string()))?
        .commit_from_memory(model)
        .wrap_err("failed to create CUDA ONNX Runtime session")
}
