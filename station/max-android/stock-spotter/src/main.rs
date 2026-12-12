use std::io::{self, Read, Write};
use std::path::Path;

use max_wake::spotter::{Detection, Spotter};

mod tflite;

const PACKAGE: &str = "com.yandex.io.sdk";
const DEFAULT_APK: &str = "/system/priv-app/ServicesIosdk/ServicesIosdk.apk";
const LIB_IN_APK: &str = "!/lib/arm64-v8a/libtflite.so";
const STOCK_CATALOG: &str = "/data/data/com.yandex.io.sdk/files/data/data/spotter.json";
const SAMPLES_PER_FRAME: usize = 160;

fn run(model_dir: &Path) -> Result<(), String> {
    let flags = std::fs::read_to_string(model_dir.join("flags.txt")).map_err(|e| e.to_string())?;
    let config = max_wake::config::parse_flags(&flags)?;
    let apk = std::process::Command::new("/system/bin/cmd")
        .args(["package", "path", PACKAGE])
        .output()
        .ok()
        .filter(|result| result.status.success())
        .and_then(|result| {
            String::from_utf8_lossy(&result.stdout)
                .lines()
                .find_map(|line| line.strip_prefix("package:"))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| DEFAULT_APK.to_owned());
    let library = format!("{apk}{LIB_IN_APK}");
    let mut spotter = Spotter::new(
        &config,
        tflite::Model::load(&library, &model_dir.join("model.tflite"))?,
    );
    eprintln!("Max stock activation model loaded: {}", config.version);

    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut audio = [0u8; SAMPLES_PER_FRAME * 2];
    let mut mono = [0i16; SAMPLES_PER_FRAME];
    let mut detections = Vec::new();
    let mut position = 0u64;
    loop {
        match input.read_exact(&mut audio) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) => return Err(error.to_string()),
        }
        for (sample, bytes) in mono.iter_mut().zip(audio.chunks_exact(2)) {
            *sample = i16::from_le_bytes([bytes[0], bytes[1]]);
        }
        detections.clear();
        // YaJarvis' existing Max bridge provides one processed channel at 16 kHz.
        spotter.push(position, &mono, &mono, &mono, &mut detections)?;
        position += SAMPLES_PER_FRAME as u64;
        if detections.iter().any(|event| matches!(event, Detection::Wake { .. })) {
            writeln!(output, "HIT алиса").map_err(|e| e.to_string())?;
            output.flush().map_err(|e| e.to_string())?;
        }
    }
}

fn main() -> std::process::ExitCode {
    let Some(directory) = std::env::args_os().nth(1) else {
        eprintln!("usage: max-alisa-spot MODEL_DIRECTORY");
        return std::process::ExitCode::FAILURE;
    };
    let result = if directory == "--model-dir" {
        std::fs::read_to_string(STOCK_CATALOG)
            .map_err(|error| error.to_string())
            .and_then(|catalog| {
                let path = max_wake::catalog::model_dir(&catalog, "activation/alisa")?;
                println!("{path}");
                Ok(())
            })
    } else {
        run(Path::new(&directory))
    };
    if let Err(error) = result {
        eprintln!("max-alisa-spot: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
