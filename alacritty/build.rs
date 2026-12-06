use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

use gl_generator::{Api, Fallbacks, GlobalGenerator, Profile, Registry};

fn main() {
    // Rerun when RELEASE_TAG changes: the script emits other rerun-if
    // directives (the embedded-font cache below), which switches Cargo to
    // exclusive re-run tracking — without this declaration a warm target dir
    // silently keeps the stale version string.
    println!("cargo:rerun-if-env-changed=RELEASE_TAG");

    // A tagged release names itself after the tag that triggered the release
    // workflow; plain builds fall back to the package version.
    let mut version =
        env::var("RELEASE_TAG").unwrap_or_else(|_| String::from(env!("CARGO_PKG_VERSION")));
    if let Some(commit_hash) = commit_hash() {
        version = format!("{version} ({commit_hash})");
    }
    println!("cargo:rustc-env=VERSION={version}");

    let dest = env::var("OUT_DIR").unwrap();
    let mut file = File::create(Path::new(&dest).join("gl_bindings.rs")).unwrap();

    Registry::new(
        Api::Gl,
        (3, 3),
        Profile::Core,
        Fallbacks::All,
        ["GL_ARB_blend_func_extended", "GL_KHR_robustness", "GL_KHR_debug"],
    )
    .write_bindings(GlobalGenerator, &mut file)
    .unwrap();

    embed_fonts();

    // Embed the icon and manifest whenever the build targets Windows —
    // including mingw cross-builds from Linux and macOS hosts, which a
    // host-based `#[cfg(windows)]` would silently skip. `CARGO_CFG_*`
    // reflects the target platform for build scripts, unlike `#[cfg]`.
    // Plain cfg flags arrive as present-but-empty (`CARGO_CFG_WINDOWS=""`),
    // so gate on presence rather than a value.
    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // Cross-building needs a resource compiler for the target:
        // `{arch}-w64-mingw32-windres` (mingw-w64) for the gnu targets,
        // `llvm-rc` for msvc. Without one the exe would silently lose its
        // icon and DPI manifest, so this fails loudly instead.
        let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        let hint = format!(
            "no resource compiler for the Windows target; install mingw-w64 \
             (provides {arch}-w64-mingw32-windres) for gnu targets, or llvm-rc for msvc",
        );
        embed_resource::compile("./windows/alacritty.rc", embed_resource::NONE)
            .manifest_required()
            .expect(&hint);
    }
}

fn commit_hash() -> Option<String> {
    Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|hash| hash.trim().into())
}

/// Download and extract the default font embedded into the binary.
///
/// The font is fetched from the latest JetBrains Mono Nerd Font Mono release at
/// build time and cached, so only cold builds hit the network. Set
/// `ALACRITTY_EMBED_FONTS=0` to build without the embedded font and
/// `ALACRITTY_FONT_CACHE` to override the cache location (for vendored builds).
/// Version-pinned font sources. The archive hashes are enforced after
/// download: a mismatch means the upstream asset changed underneath the
/// build and it must not ship bytes nobody tested. Network failures degrade
/// gracefully (the build continues without embedded fonts, like vendored
/// builds), because a fontless binary is a tested configuration while an
/// unverified one is not.
const JETBRAINS_MONO_TAG: &str = "v2.304";
const JETBRAINS_MONO_SHA256: &str =
    "6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf";
const NERD_FONTS_SYMBOLS_TAG: &str = "v3.5.1";
const NERD_FONTS_SYMBOLS_SHA256: &str =
    "fdca3682534f6f65e1ccb2345b0362ccf67d9b8eca7c8025330946e93e2473bc";

/// The default text face embedded into the binary.
const EMBEDDED_FAMILY: &str = "JetBrains Mono";

/// The static styles embedded for the default text face: (env suffix, zip
/// file stem).
const JETBRAINS_MONO_STYLES: [(&str, &str); 4] = [
    ("REGULAR", "Regular"),
    ("BOLD", "Bold"),
    ("ITALIC", "Italic"),
    ("BOLD_ITALIC", "BoldItalic"),
];

/// Download the default text face (plain JetBrains Mono) and the Nerd Font
/// symbols overlay from their pinned releases, verify them, and expose them
/// to the crate through `EMBEDDED_FONT_*`/`EMBEDDED_SYMBOLS_FONT` env vars
/// and the `embed_fonts`/`embed_symbols` cfgs.
fn embed_fonts() {
    println!("cargo:rerun-if-env-changed=ALACRITTY_EMBED_FONTS");
    println!("cargo:rerun-if-env-changed=ALACRITTY_EMBED_SYMBOLS");
    println!("cargo:rerun-if-env-changed=ALACRITTY_FONT_CACHE");
    println!("cargo:rustc-check-cfg=cfg(embed_fonts)");
    println!("cargo:rustc-check-cfg=cfg(embed_symbols)");

    if env::var("ALACRITTY_EMBED_FONTS").is_ok_and(|enabled| enabled == "0") {
        return;
    }

    let Some(cache_dir) = font_cache_dir() else { return };
    let _ = fs::create_dir_all(&cache_dir);

    // The default text face: plain JetBrains Mono, four static styles.
    let Some(jb_ttf_paths) = pinned_font(
        &cache_dir,
        "JetBrainsMono",
        JETBRAINS_MONO_TAG,
        JETBRAINS_MONO_SHA256,
        format!(
            "https://github.com/JetBrains/JetBrainsMono/releases/download/{JETBRAINS_MONO_TAG}/JetBrainsMono-{}.zip",
            JETBRAINS_MONO_TAG.strip_prefix('v').unwrap_or(JETBRAINS_MONO_TAG)
        ),
        &JETBRAINS_MONO_STYLES
            .iter()
            .map(|(_, style)| format!("JetBrainsMono-{style}.ttf"))
            .collect::<Vec<_>>(),
    ) else {
        println!("cargo:warning=JetBrains Mono unavailable; building without embedded fonts");
        return;
    };

    for ((key, _), path) in JETBRAINS_MONO_STYLES.iter().zip(&jb_ttf_paths) {
        println!("cargo:rerun-if-changed={}", path.display());
        println!("cargo:rustc-env=EMBEDDED_FONT_{key}={}", path.display());
    }
    println!("cargo:rustc-env=EMBEDDED_FONT_RELEASE={JETBRAINS_MONO_TAG}");
    println!("cargo:rustc-cfg=embed_fonts");

    // The Nerd Font symbols overlay is optional: fontless builds keep the
    // platform's classic default family.
    if env::var("ALACRITTY_EMBED_SYMBOLS").is_ok_and(|disabled| disabled == "0") {
        return;
    }
    let Some(symbols_ttf_paths) = pinned_font(
        &cache_dir,
        "NerdFontsSymbolsOnly",
        NERD_FONTS_SYMBOLS_TAG,
        NERD_FONTS_SYMBOLS_SHA256,
        format!(
            "https://github.com/ryanoasis/nerd-fonts/releases/download/{NERD_FONTS_SYMBOLS_TAG}/NerdFontsSymbolsOnly.zip"
        ),
        &vec![String::from("SymbolsNerdFontMono-Regular.ttf")],
    ) else {
        println!("cargo:warning=Nerd Font symbols unavailable; building without the symbols overlay");
        return;
    };
    println!("cargo:rerun-if-changed={}", symbols_ttf_paths[0].display());
    println!("cargo:rustc-env=EMBEDDED_SYMBOLS_FONT={}", symbols_ttf_paths[0].display());
    println!("cargo:rustc-cfg=embed_symbols");
}

/// Cache directory for the embedded fonts, inside the build target directory.
///
/// `<target>/<profile>/build/<pkg>-<hash>/out` → `<target>/embedded-fonts`.
fn font_cache_dir() -> Option<PathBuf> {
    env::var("ALACRITTY_FONT_CACHE").ok().map(|dir| dir.into()).or_else(|| {
        env::var("OUT_DIR")
            .ok()
            .and_then(|out_dir| Path::new(&out_dir).ancestors().nth(4).map(|target| target.join("embedded-fonts")))
    })
}

/// Download (or load from the cache) a pinned font archive, verify its hash,
/// extract the wanted TTFs into the cache, and return their paths in the
/// order of `wanted`.
///
/// `wanted` entries are matched against archive entries whose file name
/// equals the wanted name, so nested directories (`fonts/ttf/…`) work.
/// A hash mismatch is a hard error; network failures surface as `None`.
fn pinned_font(
    cache_dir: &Path,
    name: &str,
    tag: &str,
    sha256: &str,
    url: String,
    wanted: &[String],
) -> Option<Vec<PathBuf>> {
    let archive_path = cache_dir.join(format!("{name}-{tag}.zip"));
    let bytes = if archive_path.exists() {
        let bytes = fs::read(&archive_path).ok()?;
        verify_sha256(&bytes, sha256, &format!("{name} archive"));
        bytes
    } else {
        let bytes = fetch_url(&url, None)?;
        verify_sha256(&bytes, sha256, &format!("{name} archive"));
        fs::write(&archive_path, &bytes).ok()?;
        bytes
    };

    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&bytes))
        .map_err(|err| println!("cargo:warning={name} archive invalid: {err}"))
        .ok()?;

    let mut paths = Vec::with_capacity(wanted.len());
    for want in wanted {
        let mut found = None;
        for index in 0..archive.len() {
            let Ok(mut file) = archive.by_index(index) else { continue };
            let entry_matches = file
                .enclosed_name()
                .and_then(|entry| entry.file_name()?.to_str().map(str::to_owned))
                .is_some_and(|entry_name| entry_name.as_str() == want);
            if !entry_matches {
                continue;
            }

            let dest = cache_dir.join(format!("{name}-{tag}-{want}"));
            let mut target = File::create(&dest).ok()?;
            std::io::copy(&mut file, &mut target).ok()?;
            found = Some(dest);
            break;
        }
        let Some(dest) = found else {
            println!("cargo:warning={name} archive is missing {want}");
            return None;
        };
        println!("cargo:rerun-if-changed={}", dest.display());
        paths.push(dest);
    }
    Some(paths)
}

/// Enforce the pinned hash of a downloaded archive.
fn verify_sha256(bytes: &[u8], expected: &str, label: &str) {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let got = format!("{:x}", hasher.finalize());
    if got != expected {
        panic!(
            "{label} hash mismatch: expected sha256 {expected}, got {got}. The upstream \
             asset changed or the download was corrupted; update the pinned tag and hash \
             in build.rs or restore the referenced release."
        );
    }
}

/// Fetch a URL's body, preferring `curl` and falling back to `wget`.
///
/// System downloaders keep the build free of an HTTP dependency stack; both
/// are available on every platform the project builds on.
fn fetch_url(url: &str, accept: Option<&str>) -> Option<Vec<u8>> {
    let mut headers = vec![String::from("User-Agent: alacritty-build")];
    if let Some(accept) = accept {
        headers.push(format!("Accept: {accept}"));
    }

    let mut curl = Command::new("curl");
    curl.args(["--location", "--silent", "--show-error", "--fail", url]);
    let mut wget = Command::new("wget");
    wget.args(["-qO-", url]);
    for header in &headers {
        curl.args(["--header", header]);
        wget.arg(format!("--header={header}"));
    }

    for mut downloader in [curl, wget] {
        if let Ok(output) = downloader.output() {
            if output.status.success() && !output.stdout.is_empty() {
                return Some(output.stdout);
            }

            println!(
                "cargo:warning=font fetch via {} failed: {} {}",
                downloader.get_program().to_string_lossy(),
                output.status,
                String::from_utf8_lossy(&output.stderr),
            );
        } else {
            println!("cargo:warning=font fetch could not run {}", downloader.get_program().to_string_lossy());
        }
    }

    None
}
