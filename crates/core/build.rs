//! Embeds `vendor/ffmpeg/ffmpeg.exe.zst` when it exists (see `vendor/ffmpeg/build.sh`).
//! Without it the app runs ffmpeg from PATH.

use std::path::Path;

fn main() {
    let zst = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/ffmpeg/ffmpeg.exe.zst");
    println!("cargo::rerun-if-changed={}", zst.display());
    println!("cargo::rustc-check-cfg=cfg(embedded_ffmpeg)");
    match std::fs::read(&zst) {
        Ok(bytes) => {
            // FNV-1a, names the unpacked file so a new build never runs an old copy
            let hash = bytes.iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3));
            println!("cargo::rustc-cfg=embedded_ffmpeg");
            println!("cargo::rustc-env=TVS_FFMPEG_ZST={}", zst.canonicalize().unwrap().display());
            println!("cargo::rustc-env=TVS_FFMPEG_HASH={hash:016x}");
        }
        Err(_) => println!("cargo::warning=vendor/ffmpeg/ffmpeg.exe.zst not found, this build uses ffmpeg from PATH"),
    }
}
