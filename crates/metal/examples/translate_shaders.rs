//! The `rosemary shaders` command without the rest of the runtime, for a host
//! which cannot build it: `cargo run --release -p metal --example
//! translate_shaders -- <path>...`.

fn main() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--probe")
    {
        println!("{:#?}", metal::bundle_shaders::pipeline_capabilities());
        return;
    }
    let paths = std::env::args_os()
        .skip(1)
        .map(Into::into)
        .collect::<Vec<_>>();
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    match metal::bundle_shaders::translate(&paths, false, threads, &|_, _| {}) {
        Ok(report) => println!("{report:#?}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}
