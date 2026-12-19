//! `rosemary shaders`: translate an application's shader libraries into the
//! shader cache ahead of its first launch.

use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: rosemary shaders <file-or-directory>... [--all-adapters] [--threads N]\n\
       rosemary shaders --probe     list which pipeline extensions each GPU exposes\n\
       rosemary shaders --prebuild [--threads N]  compile the pipelines a game made before\n\
Translates every .metallib and shader pack found, for this machine's GPU, into the shader cache.";

pub(crate) fn command(args: impl Iterator<Item = OsString>) -> ExitCode {
    let mut paths = Vec::new();
    let mut all_adapters = false;
    let mut prebuild_flag = false;
    let mut threads = std::thread::available_parallelism().map_or(1, usize::from);
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--all-adapters") => all_adapters = true,
            Some("--threads") => match args.next().and_then(|n| n.to_str()?.parse().ok()) {
                Some(count) => threads = count,
                None => return usage("--threads takes a number"),
            },
            Some("--probe") => return probe(),
            Some("--prebuild") => prebuild_flag = true,
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            Some(flag) if flag.starts_with("--") => return usage(&format!("unknown flag {flag}")),
            _ => paths.push(PathBuf::from(arg)),
        }
    }
    if prebuild_flag {
        return prebuild(threads);
    }
    if paths.is_empty() {
        return usage("no path given");
    }
    let tty = std::io::stderr().is_terminal();
    let progress = |done: usize, total: usize| {
        if tty && (done % 16 == 0 || done == total) {
            eprint!("\rtranslating {done}/{total}");
            let _ = std::io::stderr().flush();
        }
    };
    let result = metal::bundle_shaders::translate(&paths, all_adapters, threads, &progress);
    if tty {
        eprintln!();
    }
    match result {
        Ok(report) => {
            println!(
                "{} files, {} libraries, {} modules, {} source files: {} failed, {} with function constants (translated at use); {:.1}s; cache {} hits, {} misses, {} writes, {} errors",
                report.files,
                report.libraries,
                report.modules,
                report.sources,
                report.failed,
                report.specialized,
                report.elapsed.as_secs_f64(),
                report.cache.hits,
                report.cache.misses,
                report.cache.writes,
                report.cache.errors,
            );
            for reason in &report.reasons {
                println!("  refused: {reason}");
            }
            // A refusal is the same one the guest meets at run time, so it is
            // reported but does not make the run fail.
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("rosemary shaders: {error}");
            ExitCode::FAILURE
        }
    }
}

fn usage(message: &str) -> ExitCode {
    eprintln!("rosemary shaders: {message}\n{USAGE}");
    ExitCode::from(2)
}

/// Which Vulkan extensions each adapter lists that decide how graphics
/// pipelines can be made without a compile at draw time.
fn probe() -> ExitCode {
    match metal::bundle_shaders::pipeline_capabilities() {
        Ok(adapters) => {
            for (name, listed) in adapters {
                println!("{name}");
                for (extension, present) in listed {
                    println!("  {} {extension}", if present { "yes" } else { "no " });
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("rosemary shaders: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Compile the pipeline states kept from earlier runs into the pipeline cache.
fn prebuild(threads: usize) -> ExitCode {
    match metal::bundle_shaders::prebuild(threads) {
        Ok(report) => {
            println!(
                "{} render and {} compute pipeline states, {} variants, {} skipped; {:.1}s",
                report.render,
                report.compute,
                report.variants,
                report.skipped,
                report.elapsed.as_secs_f64(),
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("rosemary shaders: {error}");
            ExitCode::FAILURE
        }
    }
}
