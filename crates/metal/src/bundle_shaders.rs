//! Translate the shader libraries an application ships before it asks for
//! them, so the first launch finds each one in the shader cache instead of
//! translating it on the thread that is encoding a frame.
//!
//! A library is translated on the Vulkan device's profile, and the cache is
//! keyed by that profile, so this runs on the machine that will play: at
//! install, or when a new build of the application arrives. It only reads
//! the files it is given.
//!
//! Applications may keep many precompiled libraries in one pack file, so a
//! file is searched for `MTLB` headers rather than parsed by its own layout.
//! A header is trusted only where its declared length fits the file and the
//! translator accepts the library at that range.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MAGIC: &[u8; 4] = b"MTLB";
/// Offset of the library's total length, a little-endian `u64`.
const LENGTH_OFFSET: usize = 16;
/// The fixed header which precedes everything a library holds.
const HEADER_SIZE: usize = 0x58;
/// Files this large are not a shader pack.
const FILE_LIMIT: u64 = 1 << 30;
/// File extensions which can hold a library.
const EXTENSIONS: [&str; 3] = ["metallib", "pack", "shaders"];

/// What a run did.
#[derive(Debug, Default)]
pub struct Report {
    pub files: usize,
    pub libraries: usize,
    /// AIR modules handed to the translator.
    pub modules: usize,
    /// Modules the translator refused, with the first reason of each kind.
    pub failed: usize,
    pub reasons: Vec<String>,
    /// Libraries which declare function constants, which are translated again
    /// with the guest's values when a function is made and cannot be done
    /// ahead.
    pub specialized: usize,
    /// Metal source files translated, which the program compiles with
    /// `newLibraryWithSource:`. INFERRED: they are keyed as an empty macro
    /// list and the file's own text, which is what a program passing its
    /// source unchanged and no macros asks for; one that differs misses.
    pub sources: usize,
    pub elapsed: Duration,
    /// Cache activity during the run.
    pub cache: metal_translate::cache::Stats,
}

/// The device extensions which decide how a graphics pipeline can be made
/// without a compile at draw time, and whether each adapter lists them.
const PIPELINE_EXTENSIONS: [&str; 6] = [
    "VK_EXT_shader_object",
    "VK_EXT_graphics_pipeline_library",
    "VK_KHR_dynamic_rendering",
    "VK_EXT_extended_dynamic_state3",
    "VK_EXT_vertex_input_dynamic_state",
    "VK_KHR_pipeline_binary",
];

/// Each adapter's name, and for each of [`PIPELINE_EXTENSIONS`] whether it
/// lists it.
pub fn pipeline_capabilities() -> Result<Vec<(String, Vec<(&'static str, bool)>)>, String> {
    let adapters = crate::vulkan::adapters().map_err(str::to_owned)?;
    Ok(adapters
        .iter()
        .map(|adapter| {
            let listed = PIPELINE_EXTENSIONS
                .iter()
                .map(|name| (*name, adapter.extensions.iter().any(|have| have == name)))
                .collect();
            (adapter.name.clone(), listed)
        })
        .collect())
}

/// The libraries inside `file`: ranges that start at an `MTLB` header, whose
/// declared length fits, and which the translator can split into modules.
pub fn carve(file: &[u8]) -> Vec<&[u8]> {
    let mut libraries = Vec::new();
    let mut at = 0;
    while let Some(found) = file[at..]
        .windows(MAGIC.len())
        .position(|window| window == MAGIC)
    {
        let start = at + found;
        at = start + MAGIC.len();
        let Some(length) = file
            .get(start + LENGTH_OFFSET..start + LENGTH_OFFSET + size_of::<u64>())
            .map(|bytes| u64::from_le_bytes(bytes.try_into().expect("eight bytes")))
            .and_then(|length| usize::try_from(length).ok())
        else {
            continue;
        };
        let Some(range) = file.get(start..start.saturating_add(length)) else {
            continue;
        };
        if length < HEADER_SIZE || metal_translate::metallib_airs(range).is_err() {
            continue;
        }
        libraries.push(range);
        at = start + length;
    }
    libraries
}

/// `file` as Metal source, if it is text which includes the Metal standard
/// library. A shader pack is not.
fn metal_source(file: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(file).ok()?;
    text.contains("<metal_stdlib>").then_some(text)
}

/// Every file under `paths` which can hold libraries.
pub fn find_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(path: &Path, files: &mut Vec<PathBuf>) {
        let Ok(metadata) = std::fs::metadata(path) else {
            return;
        };
        if metadata.is_dir() {
            if let Ok(entries) = std::fs::read_dir(path) {
                let mut entries = entries
                    .flatten()
                    .map(|entry| entry.path())
                    .collect::<Vec<_>>();
                entries.sort();
                for entry in entries {
                    walk(&entry, files);
                }
            }
        } else if metadata.len() <= FILE_LIMIT
            && path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| EXTENSIONS.contains(&extension))
        {
            files.push(path.to_owned());
        }
    }
    let mut files = Vec::new();
    for path in paths {
        walk(path, &mut files);
    }
    files
}

/// Translate every library under `paths` for each adapter's profile in
/// `all_adapters`, or for the one a guest gets by default, into the shader
/// cache. `progress` is told the count done and the total.
pub fn translate(
    paths: &[PathBuf],
    all_adapters: bool,
    threads: usize,
    progress: &(dyn Fn(usize, usize) + Sync),
) -> Result<Report, String> {
    let started = Instant::now();
    let adapters = crate::vulkan::adapters().map_err(str::to_owned)?;
    let targets = adapters
        .iter()
        .take(if all_adapters { adapters.len() } else { 1 })
        .map(|adapter| &adapter.target)
        .collect::<Vec<_>>();
    if targets.is_empty() {
        return Err("no Vulkan adapter to translate for".to_owned());
    }
    let files = find_files(paths);
    let mut report = Report {
        files: files.len(),
        ..Report::default()
    };
    // Held for the run: each carved library borrows from its file.
    let contents = files
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .collect::<Vec<_>>();
    let libraries = contents
        .iter()
        .flat_map(|file| carve(file))
        .collect::<Vec<_>>();
    report.libraries = libraries.len();
    let passes = metal_translate::PassPipeline::from_env();
    for source in contents.iter().filter_map(|file| metal_source(file)) {
        for target in &targets {
            match metal_translate::MslSource::load_cached(source, &[], target, passes) {
                Ok(_) => report.sources += 1,
                Err(error) => {
                    report.failed += 1;
                    report.reasons.push(error.to_string());
                }
            }
        }
    }
    let total = libraries.len() * targets.len();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let results = std::sync::Mutex::new(Report::default());
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| {
                let mut local = Report::default();
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(library) = libraries.get(index / targets.len()) else {
                        break;
                    };
                    let target = targets[index % targets.len()];
                    translate_library(library, target, passes, &mut local);
                    progress(done.fetch_add(1, Ordering::Relaxed) + 1, total);
                }
                let mut shared = results.lock().unwrap_or_else(|e| e.into_inner());
                shared.modules += local.modules;
                shared.failed += local.failed;
                shared.specialized += local.specialized;
                for reason in local.reasons {
                    if shared.reasons.len() < 8 && !shared.reasons.contains(&reason) {
                        shared.reasons.push(reason);
                    }
                }
            });
        }
    });
    metal_translate::cache::flush();
    let shared = results.into_inner().unwrap_or_else(|e| e.into_inner());
    report.modules = shared.modules;
    report.specialized = shared.specialized;
    report.failed += shared.failed;
    report.reasons.extend(shared.reasons);
    report.cache = metal_translate::cache::stats();
    report.elapsed = started.elapsed();
    Ok(report)
}

fn translate_library(
    library: &[u8],
    target: &metal_translate::TargetProfile,
    passes: &metal_translate::PassPipeline,
    report: &mut Report,
) {
    let Ok(modules) = metal_translate::metallib_airs(library) else {
        return;
    };
    for air in modules {
        report.modules += 1;
        let input = metal_translate::AirInput::Bitcode(air);
        match metal_translate::cache::translate_cached_with(input, target, passes) {
            Ok(translated) => {
                if !translated.function_constants.is_empty() {
                    report.specialized += 1;
                }
            }
            Err(error) => {
                report.failed += 1;
                report.reasons.push(error.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_without_libraries_yields_none() {
        assert!(carve(b"").is_empty());
        assert!(carve(b"MTLB").is_empty());
        // A header which declares more than the file holds is not a library.
        let mut file = b"xxMTLB".to_vec();
        file.resize(LENGTH_OFFSET + 2 + 8, 0);
        file[2 + LENGTH_OFFSET..2 + LENGTH_OFFSET + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(carve(&file).is_empty());
    }

    #[test]
    fn metal_source_is_text_with_the_standard_library() {
        assert!(metal_source(b"#include <metal_stdlib>\nkernel void f() {}").is_some());
        assert!(metal_source(b"MTLB\0\xff").is_none());
        assert!(metal_source(b"int main() {}").is_none());
    }

    #[test]
    fn only_shader_file_extensions_are_searched() {
        let directory =
            std::env::temp_dir().join(format!("rosemary-shader-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("nested")).expect("a directory");
        for name in [
            "a.metallib",
            "nested/b.pack",
            "e.shaders",
            "c.txt",
            "nested/d.png",
        ] {
            std::fs::write(directory.join(name), b"x").expect("a file");
        }
        let found = find_files(std::slice::from_ref(&directory))
            .into_iter()
            .map(|path| path.strip_prefix(&directory).expect("inside").to_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            found,
            vec![
                PathBuf::from("a.metallib"),
                PathBuf::from("e.shaders"),
                PathBuf::from("nested/b.pack")
            ]
        );
        let _ = std::fs::remove_dir_all(&directory);
    }
}

/// What [`prebuild`] made.
#[derive(Debug, Default)]
pub struct PrebuildReport {
    pub render: usize,
    pub compute: usize,
    pub variants: usize,
    pub skipped: usize,
    pub elapsed: Duration,
}

/// Compile every pipeline state a game made on an earlier run into this
/// machine's pipeline cache, so the next launch finds them compiled.
pub fn prebuild(threads: usize) -> Result<PrebuildReport, String> {
    let started = Instant::now();
    crate::bootstrap();
    let adapters = crate::vulkan::adapters().map_err(str::to_owned)?;
    let adapter = adapters.first().ok_or("no Vulkan adapter")?;
    let gpu = adapter.gpu().map_err(str::to_owned)?;
    let report = crate::pipeline::prebuild::replay(gpu, threads);
    gpu.save_pipeline_cache();
    Ok(PrebuildReport {
        render: report.render,
        compute: report.compute,
        variants: report.variants,
        skipped: report.skipped,
        elapsed: started.elapsed(),
    })
}
