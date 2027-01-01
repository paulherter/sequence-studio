// SPDX-License-Identifier: GPL-3.0-or-later
//! Measuring only: which clips the Stabilizer reads when the sequence changes and after a restart, on a real project.
//! usage: cargo run --profile loop -p sq-app-hosts --example gyro_files_read -- <copy.sqproj> <new empty cache folder>
//! Asks the engine what the monitor asks at each sequence change (`prepare_gyro`), with the project kept as the app does.

use sq_app_hosts::gyroflow_host::{GyroflowLink, PathOf, project_pairs};
use sq_gyroflow::GyroEngine;
use sq_render::program::{GyroMaps, GyroReadiness};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let [_, project, cache] = args.as_slice() else { return Err("project and cache folder".into()) };
    let data = std::fs::read(format!("{project}/project.json")).map_err(|e| e.to_string())?;
    let project = sq_core_file::ProjectFile::without_fixups().decode(&data, None).map_err(|e| format!("{e:?}"))?;
    let media = project.media.clone();
    let paths: PathOf = Arc::new(move |id| media.iter().find(|m| m.id == id).map(|m| m.path.clone()));
    for start in ["new", "restarted"] {
        let folder = std::path::PathBuf::from(cache);
        let engine = Arc::new(GyroEngine::with_folder(move || Some(folder.clone())));
        GyroflowLink::new(Arc::clone(&engine)).keep_project(&project, &paths);
        for index in [0, 1, 2, 1, 0, 2] {
            let Some(t) = project.timelines.get(index) else { return Err("three sequences expected".into()) };
            let (before, began) = (engine.files_read(), Instant::now());
            let mut one = project.clone();
            one.timelines = vec![t.clone()].into();
            let asked = project_pairs(&one, &paths);
            engine.expect_clips(asked.len());
            for (p, o) in &asked {
                engine.prepare(p, o);
            }
            let failed = asked
                .iter()
                .filter(|(p, o)| engine.readiness(p, o, Duration::from_secs(120)) != GyroReadiness::Ready)
                .count();
            println!(
                "{start:>9} {:<18} {} stabilized clips, {} files read, all ready after {:.2} s, {failed} not ready",
                t.name,
                asked.len(),
                engine.files_read() - before,
                began.elapsed().as_secs_f64()
            );
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    Ok(())
}
