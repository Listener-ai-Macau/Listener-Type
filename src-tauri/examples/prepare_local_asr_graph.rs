//! Exports a CPU Extended graph from the verified upstream ONNX model.
//! Pass the packaged onnxruntime.dll, the original ONNX, and a new output ONNX.
//! Keep the original tokens.txt. Verify weights and runtime against the asset manifest.

#[cfg(target_os = "windows")]
fn main() -> Result<(), String> {
    use ort::session::{builder::GraphOptimizationLevel, Session};
    use std::path::PathBuf;

    let input_paths: Vec<_> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [runtime, original, output] = input_paths.as_slice() else {
        return Err("Expected onnxruntime.dll, original .onnx, and new output .onnx".into());
    };
    if !runtime.is_file() || !original.is_file() || output.exists()
        || output.extension().and_then(|ext| ext.to_str()) != Some("onnx")
    {
        return Err("An existing runtime, existing source, and new .onnx destination are required".into());
    }
    let _ = ort::init_from(runtime).map_err(|err| err.to_string())?.commit();
    Session::builder()
        .map_err(|err| err.to_string())?
        .with_intra_threads(2)
        .map_err(|err| err.to_string())?
        .with_inter_threads(2)
        .map_err(|err| err.to_string())?
        .with_optimization_level(GraphOptimizationLevel::Level2)
        .map_err(|err| err.to_string())?
        .with_optimized_model_path(output)
        .map_err(|err| err.to_string())?
        .commit_from_file(original)
        .map_err(|err| err.to_string())?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("Use the bundled Windows runtime to export the Windows ASR models.");
    std::process::exit(1);
}
