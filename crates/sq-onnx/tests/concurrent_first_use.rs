//! check: T23-1. Several threads meet an unloaded ONNX Runtime at the same moment (two analysis jobs starting together, a
//! transcription next to a scene detection). Every one must get a working session; none may crash. This file holds ONE test
//! because the runtime is loaded once per process: a second test would find it loaded and prove nothing.
//! Inputs: `SQ_ONNXRUNTIME_LIB` (the pinned runtime) and `SQ_ONNX_TEST_MODEL` (any small or large .onnx file).

use sq_onnx::onnx_model::{OnnxModel, Provider};
use std::sync::{Arc, Barrier};

#[test]
fn threads_that_meet_an_unloaded_runtime_all_get_a_working_session() {
    let (Ok(lib), Ok(model)) = (std::env::var("SQ_ONNXRUNTIME_LIB"), std::env::var("SQ_ONNX_TEST_MODEL")) else {
        sq_os::skip_test!("not checked: SQ_ONNXRUNTIME_LIB or SQ_ONNX_TEST_MODEL is not set");
    };
    const WATCHERS: usize = 3;
    assert!(!OnnxModel::is_available(), "the runtime must not be loaded yet");
    let gate = Arc::new(Barrier::new(WATCHERS + 1));
    // Watchers do what the app does when a second job starts while the first one is loading: poll "is it there?" and open
    // a model the moment the answer is yes. The loader is the first job.
    let watchers: Vec<_> = (0..WATCHERS)
        .map(|_| {
            let (gate, model) = (Arc::clone(&gate), model.clone());
            std::thread::spawn(move || -> Result<(), String> {
                gate.wait();
                while !OnnxModel::is_available() {
                    std::hint::spin_loop();
                }
                let m = OnnxModel::with_provider(&model, Provider::Cpu, None, 1).map_err(|e| e.to_string())?;
                if m.input_names.is_empty() { Err("the model reports no inputs".to_string()) } else { Ok(()) }
            })
        })
        .collect();
    let loader = {
        let gate = Arc::clone(&gate);
        std::thread::spawn(move || {
            gate.wait();
            OnnxModel::load_runtime(Some(&lib)).map_err(|e| e.to_string())
        })
    };
    assert_eq!(loader.join().expect("the loader thread panicked"), Ok(()));
    for (i, w) in watchers.into_iter().enumerate() {
        let r = w.join().expect("a watcher thread panicked");
        assert_eq!(r, Ok(()), "watcher {i} did not get a working session");
    }
}
