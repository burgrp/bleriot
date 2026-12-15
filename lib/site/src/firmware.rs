//! Builds and flashes node firmware from a generated entry point.
//!
//! Board-owned, typed profiles become structured tool invocations; no board-
//! or deployment-provided shell fragment is ever executed. The generated crate
//! lives in a private per-instance directory under `.bleriot/firmware` in the
//! site's Cargo workspace, because it contains the node's secret key.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use bleriot_shared::firmware::{Chip, ConnectMode, Manifest, PyOcdProfile};
use serde_json::Value;
use tracing::debug;

const BUILD_STATE_DIR: &str = ".bleriot";
const IMAGE_NAME: &str = "image.elf";
const BINARY_NAME: &str = "firmware";
const NODE_PACKAGE: &str = "bleriot-node";

/// Optional stages after the mandatory build. They always run in the order
/// disassembly, flash, then RTT.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BuildOptions {
    /// Write `disassembly.txt`.
    pub disassembly: bool,
    /// Flash the image.
    pub flash: bool,
    /// Open RTT.
    pub rtt: bool,
}

/// One build stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Compile the generated crate.
    Build,
    /// Disassemble the image.
    Disassembly,
    /// Flash the image.
    Flash,
    /// Open RTT.
    Rtt,
}

/// Returns the stages for `options` in execution order.
pub fn build_steps(options: BuildOptions) -> Vec<Step> {
    let mut steps = vec![Step::Build];
    if options.disassembly {
        steps.push(Step::Disassembly);
    }
    if options.flash {
        steps.push(Step::Flash);
    }
    if options.rtt {
        steps.push(Step::Rtt);
    }
    steps
}

/// The deployment data and board profile of one firmware operation.
#[derive(Clone, Debug, Default)]
pub struct Request {
    /// Inventory instance name.
    pub instance_name: String,
    /// Generated `main.rs` with the instance's provisioning and configuration.
    pub source: String,
    /// Crates that the rendered config literal refers to.
    pub config_crates: Vec<String>,
    /// Firmware crate and policy.
    pub manifest: Manifest,
    /// MCU tool targets.
    pub chip: Chip,
    /// Directory where the Cargo workspace search starts; `None` uses the
    /// current directory.
    pub workspace_dir: Option<PathBuf>,
}

/// External tool lookup. Tests substitute fake tools through `path`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tools {
    pub(crate) path: Option<OsString>,
}

impl Tools {
    fn search_path(&self) -> OsString {
        self.path
            .clone()
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default()
    }

    fn find(&self, name: &str) -> Option<PathBuf> {
        std::env::split_paths(&self.search_path())
            .map(|dir| dir.join(name))
            .find(|candidate| {
                fs::metadata(candidate)
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            })
    }

    fn require(&self, name: &str) -> Result<()> {
        self.find(name)
            .map(|_| ())
            .ok_or_else(|| anyhow!("required tool {name:?} not found"))
    }

    fn cargo(&self) -> String {
        if self.path.is_none()
            && let Some(cargo) = std::env::var_os("CARGO")
        {
            return cargo.to_string_lossy().into_owned();
        }
        "cargo".into()
    }

    fn command(&self, program: &str, dir: &Path) -> Command {
        let program = self.find(program).unwrap_or_else(|| PathBuf::from(program));
        let mut command = Command::new(program);
        command.current_dir(dir);
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        command
    }

    fn run(&self, mut command: Command) -> Result<()> {
        debug!(?command, "running firmware tool");
        let name = command.get_program().to_string_lossy().into_owned();
        let status = command.status().with_context(|| format!("{name}: start"))?;
        if !status.success() {
            bail!("{name}: {status}");
        }
        Ok(())
    }

    fn output(&self, mut command: Command) -> Result<String> {
        debug!(?command, "running firmware tool");
        let name = command.get_program().to_string_lossy().into_owned();
        let output = command.output().with_context(|| format!("{name}: start"))?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
            bail!("{name}: {}: {message}", output.status);
        }
        Ok(String::from_utf8(output.stdout)?)
    }
}

/// Generates and compiles one node firmware, then runs the optional stages in
/// order.
pub fn build(request: &Request, options: BuildOptions) -> Result<()> {
    build_with(&Tools::default(), request, options)
}

pub(crate) fn build_with(tools: &Tools, request: &Request, options: BuildOptions) -> Result<()> {
    request.manifest.validate()?;
    preflight_build(tools, request, options)?;
    let start = request
        .workspace_dir
        .clone()
        .unwrap_or(std::env::current_dir()?);
    let workspace = find_workspace_root(tools, &start)?;
    let metadata = cargo_metadata(tools, &workspace)?;
    let dependencies = resolve_dependencies(&metadata, request)?;

    let firmware_dir = workspace.join(BUILD_STATE_DIR).join("firmware");
    let build_dir = firmware_dir.join(safe_instance_name(&request.instance_name));
    for dir in [
        workspace.join(BUILD_STATE_DIR),
        firmware_dir.clone(),
        build_dir.clone(),
    ] {
        fs::create_dir_all(&dir)
            .with_context(|| format!("creating firmware build directory {}", dir.display()))?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .context("securing firmware directory")?;
    }
    write_private(
        &build_dir.join("Cargo.toml"),
        &render_manifest(request, &dependencies),
    )?;
    write_private(&build_dir.join("build.rs"), BUILD_SCRIPT)?;
    write_private(&build_dir.join("main.rs"), &request.source)?;
    let lock = build_dir.join("Cargo.lock");
    match fs::read(workspace.join("Cargo.lock")) {
        Ok(contents) => write_private(&lock, &String::from_utf8_lossy(&contents))?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let _ = fs::remove_file(&lock);
        }
        Err(err) => return Err(err).context("reading workspace Cargo.lock"),
    }

    let target_dir = firmware_dir.join("target");
    for step in build_steps(options) {
        match step {
            Step::Build => {
                let mut command = tools.command(&tools.cargo(), &build_dir);
                command
                    .args(["build", "--release", "--target", request.chip.rust_target])
                    .env("CARGO_TARGET_DIR", &target_dir);
                tools.run(command)?;
                let elf = target_dir
                    .join(request.chip.rust_target)
                    .join("release")
                    .join(BINARY_NAME);
                let image = build_dir.join(IMAGE_NAME);
                fs::copy(&elf, &image).with_context(|| format!("copying {}", elf.display()))?;
                fs::set_permissions(&image, fs::Permissions::from_mode(0o600))
                    .context("securing firmware image")?;
                match elf_memory_usage(&fs::read(&image)?) {
                    Ok(usage) => println!(
                        "{}: flash {} bytes, RAM {} bytes (static)",
                        image.display(),
                        usage.flash,
                        usage.ram
                    ),
                    Err(err) => eprintln!("warning: {}: {err}", image.display()),
                }
            }
            Step::Disassembly => {
                let path = build_dir.join("disassembly.txt");
                let file = fs::OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .mode(0o600)
                    .open(&path)
                    .context("creating disassembly")?;
                let mut command = tools.command("arm-none-eabi-objdump", &build_dir);
                command.args(["-dS", IMAGE_NAME]).stdout(file);
                tools.run(command)?;
            }
            Step::Flash => {
                reclaim_probe(tools, &build_dir, &request.manifest.pyocd)?;
                let mut command = tools.command("pyocd", &build_dir);
                command.args(pyocd_load_args(&request.chip, &request.manifest.pyocd));
                tools.run(command)?;
            }
            Step::Rtt => {
                let mut command = tools.command("pyocd", &build_dir);
                command.args(pyocd_rtt_args(&request.chip, &request.manifest.pyocd));
                tools.run(command)?;
            }
        }
    }
    Ok(())
}

/// Opens an RTT session without generating or building firmware.
pub fn rtt(request: &Request) -> Result<()> {
    direct_tool(&Tools::default(), request, pyocd_rtt_args)
}

/// Starts a pyOCD GDB server without generating or building firmware.
pub fn gdb(request: &Request) -> Result<()> {
    direct_tool(&Tools::default(), request, pyocd_gdb_args)
}

/// Installs the node chip's CMSIS pack.
pub fn install_pack(request: &Request) -> Result<()> {
    request.manifest.validate()?;
    let tools = Tools::default();
    tools.require("pyocd")?;
    if request.chip.cmsis_pack.is_empty() {
        bail!("firmware chip has no CMSIS pack");
    }
    let dir = request
        .workspace_dir
        .clone()
        .unwrap_or(std::env::current_dir()?);
    let mut command = tools.command("pyocd", &dir);
    command.args(["pack", "install", request.chip.cmsis_pack]);
    tools.run(command)
}

pub(crate) fn direct_tool(
    tools: &Tools,
    request: &Request,
    args: impl Fn(&Chip, &PyOcdProfile) -> Vec<String>,
) -> Result<()> {
    request.manifest.validate()?;
    tools.require("pyocd")?;
    if request.chip.pyocd_target.is_empty() {
        bail!("firmware chip has no pyOCD target");
    }
    let dir = request
        .workspace_dir
        .clone()
        .unwrap_or(std::env::current_dir()?);
    let mut command = tools.command("pyocd", &dir);
    command.args(args(&request.chip, &request.manifest.pyocd));
    tools.run(command)
}

fn preflight_build(tools: &Tools, request: &Request, options: BuildOptions) -> Result<()> {
    if request.source.is_empty() {
        bail!("generated firmware source is required");
    }
    if request.chip.rust_target.is_empty() {
        bail!("firmware chip has no Rust target");
    }
    if tools.path.is_some() || std::env::var_os("CARGO").is_none() {
        tools.require("cargo")?;
    }
    if options.disassembly {
        tools.require("arm-none-eabi-objdump")?;
    }
    if options.flash || options.rtt {
        if request.chip.pyocd_target.is_empty() {
            bail!("firmware chip has no pyOCD target");
        }
        tools.require("pyocd")?;
    }
    if options.flash && request.manifest.pyocd.reclaim {
        tools.require("pkill")?;
    }
    Ok(())
}

fn reclaim_probe(tools: &Tools, dir: &Path, profile: &PyOcdProfile) -> Result<()> {
    if !profile.reclaim {
        return Ok(());
    }
    let mut command = tools.command("pkill", dir);
    command.arg("pyocd");
    let status = command.status().context("pkill pyocd")?;
    // Exit status 1 means that no pyOCD process was running.
    if !status.success() && status.code() != Some(1) {
        bail!("pkill pyocd: {status}");
    }
    if profile.reclaim_delay_ms != 0 {
        std::thread::sleep(std::time::Duration::from_millis(u64::from(
            profile.reclaim_delay_ms,
        )));
    }
    Ok(())
}

fn find_workspace_root(tools: &Tools, start: &Path) -> Result<PathBuf> {
    let mut command = tools.command(&tools.cargo(), start);
    command.args(["locate-project", "--workspace", "--message-format", "plain"]);
    let manifest = tools
        .output(command)
        .context("locating the Cargo workspace")?;
    let manifest = PathBuf::from(manifest.trim());
    manifest
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| anyhow!("invalid workspace manifest path {}", manifest.display()))
}

fn cargo_metadata(tools: &Tools, workspace: &Path) -> Result<Value> {
    let mut command = tools.command(&tools.cargo(), workspace);
    command.args(["metadata", "--format-version", "1"]);
    let output = tools.output(command).context("reading Cargo metadata")?;
    serde_json::from_str(&output).context("decoding Cargo metadata")
}

/// A path dependency of the generated crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Dependency {
    pub(crate) package: String,
    pub(crate) dir: PathBuf,
    pub(crate) features: Vec<String>,
}

fn package_dir(package: &Value) -> Option<PathBuf> {
    package
        .get("manifest_path")?
        .as_str()
        .map(Path::new)?
        .parent()
        .map(Path::to_path_buf)
}

fn find_package(metadata: &Value, matches: impl Fn(&Value) -> bool) -> Option<&Value> {
    let packages = metadata.get("packages")?.as_array()?;
    // Prefer workspace members (no source) over registry or git copies.
    let mut candidates = packages.iter().filter(|package| matches(package));
    let first = candidates.next()?;
    if first.get("source").is_none_or(Value::is_null) {
        return Some(first);
    }
    candidates
        .find(|package| package.get("source").is_none_or(Value::is_null))
        .or(Some(first))
}

fn by_name<'a>(metadata: &'a Value, name: &str) -> Option<&'a Value> {
    find_package(metadata, |package| {
        package.get("name").and_then(Value::as_str) == Some(name)
    })
}

fn by_lib_name<'a>(metadata: &'a Value, crate_name: &str) -> Option<&'a Value> {
    find_package(metadata, |package| {
        package
            .get("targets")
            .and_then(Value::as_array)
            .is_some_and(|targets| {
                targets.iter().any(|target| {
                    target.get("name").and_then(Value::as_str) == Some(crate_name)
                        && target
                            .get("kind")
                            .and_then(Value::as_array)
                            .is_some_and(|kinds| {
                                kinds
                                    .iter()
                                    .any(|kind| matches!(kind.as_str(), Some("lib" | "rlib")))
                            })
                })
            })
    })
}

pub(crate) fn resolve_dependencies(metadata: &Value, request: &Request) -> Result<Vec<Dependency>> {
    let mut dependencies: Vec<Dependency> = Vec::new();
    let mut add = |package: &Value, features: Vec<String>| -> Result<()> {
        let name = package
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("package without name"))?;
        if dependencies
            .iter()
            .any(|dependency| dependency.package == name)
        {
            return Ok(());
        }
        let dir =
            package_dir(package).ok_or_else(|| anyhow!("package {name:?} has no manifest path"))?;
        dependencies.push(Dependency {
            package: name.to_string(),
            dir,
            features,
        });
        Ok(())
    };
    let firmware = by_name(metadata, request.manifest.package).ok_or_else(|| {
        anyhow!(
            "firmware package {:?} is not in the Cargo workspace dependency graph",
            request.manifest.package
        )
    })?;
    add(
        firmware,
        request
            .manifest
            .cargo
            .features
            .iter()
            .map(|feature| feature.to_string())
            .collect(),
    )?;
    let node = by_name(metadata, NODE_PACKAGE).ok_or_else(|| {
        anyhow!("package {NODE_PACKAGE:?} is not in the Cargo workspace dependency graph")
    })?;
    add(node, Vec::new())?;
    for crate_name in &request.config_crates {
        let package = by_lib_name(metadata, crate_name).ok_or_else(|| {
            anyhow!("config crate {crate_name:?} is not in the Cargo workspace dependency graph")
        })?;
        add(package, Vec::new())?;
    }
    Ok(dependencies)
}

const BUILD_SCRIPT: &str = "// Generated by \"bleriot node build\"; DO NOT EDIT.\n\
fn main() {\n    \
println!(\"cargo:rustc-link-arg=--nmagic\");\n    \
println!(\"cargo:rustc-link-arg=-Tlink.x\");\n\
}\n";

fn toml_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(crate) fn render_manifest(request: &Request, dependencies: &[Dependency]) -> String {
    let mut out = format!(
        "# Generated by \"bleriot node build\" for instance {}; DO NOT EDIT.\n\
         [package]\nname = \"bleriot-firmware\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\nbuild = \"build.rs\"\n\n\
         [[bin]]\nname = \"{BINARY_NAME}\"\npath = \"main.rs\"\ntest = false\nbench = false\n\n\
         [dependencies]\n",
        toml_string(&request.instance_name)
    );
    for dependency in dependencies {
        out.push_str(&format!(
            "{} = {{ path = {}",
            toml_string(&dependency.package),
            toml_string(&dependency.dir.to_string_lossy())
        ));
        if !dependency.features.is_empty() {
            let features: Vec<String> = dependency
                .features
                .iter()
                .map(|feature| toml_string(feature))
                .collect();
            out.push_str(&format!(", features = [{}]", features.join(", ")));
        }
        out.push_str(" }\n");
    }
    out.push_str(&format!(
        "\n[profile.release]\nopt-level = {}\nlto = true\ncodegen-units = 1\ndebug = 2\npanic = \"abort\"\nincremental = false\n\n\
         [profile.dev]\npanic = \"abort\"\n\n\
         # A standalone package, even inside the site workspace directory.\n[workspace]\n",
        request.manifest.cargo.opt_level.toml()
    ));
    out
}

fn write_private(path: &Path, contents: &str) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    file.write_all(contents.as_bytes())?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("securing {}", path.display()))
}

/// Maps an instance name to one safe directory component. Distinct names give
/// distinct directories, and `.` or `..` never escape.
pub fn safe_instance_name(name: &str) -> String {
    if name.is_empty() {
        return "default".into();
    }
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    match out.as_str() {
        "." => "%2E".into(),
        ".." => "%2E%2E".into(),
        _ => out,
    }
}

fn append_pyocd_options(args: &mut Vec<String>, frequency_hz: u32, mode: Option<ConnectMode>) {
    if frequency_hz != 0 {
        args.extend(["-f".to_string(), frequency_hz.to_string()]);
    }
    if let Some(mode) = mode {
        args.extend(["-M".to_string(), mode.as_str().to_string()]);
    }
}

pub(crate) fn pyocd_load_args(chip: &Chip, profile: &PyOcdProfile) -> Vec<String> {
    let mut args = vec!["load".to_string(), "-t".into(), chip.pyocd_target.into()];
    append_pyocd_options(&mut args, profile.frequency_hz, profile.load_mode);
    args.push(IMAGE_NAME.into());
    args
}

pub(crate) fn pyocd_rtt_args(chip: &Chip, profile: &PyOcdProfile) -> Vec<String> {
    let mut args = vec!["rtt".to_string(), "-t".into(), chip.pyocd_target.into()];
    append_pyocd_options(&mut args, profile.frequency_hz, profile.rtt_mode);
    args
}

pub(crate) fn pyocd_gdb_args(chip: &Chip, profile: &PyOcdProfile) -> Vec<String> {
    let mut args = vec![
        "gdb".to_string(),
        "--target".into(),
        chip.pyocd_target.into(),
    ];
    append_pyocd_options(&mut args, profile.frequency_hz, profile.gdb_mode);
    args.extend(["--semihosting".into(), "--persist".into()]);
    args
}

/// Static memory use of a firmware image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryUsage {
    /// Bytes stored in flash: code, read-only data, and initial values of `.data`.
    pub flash: u64,
    /// Bytes of statically allocated RAM: `.data`, `.bss`, and similar sections.
    pub ram: u64,
}

/// Sums the allocated sections of a little-endian ELF32 image.
pub fn elf_memory_usage(image: &[u8]) -> Result<MemoryUsage> {
    const SHF_WRITE: u32 = 1;
    const SHF_ALLOC: u32 = 2;
    const SHT_NOBITS: u32 = 8;
    if image.len() < 52 || &image[..4] != b"\x7fELF" {
        bail!("not an ELF image");
    }
    if image[4] != 1 || image[5] != 1 {
        bail!("not a little-endian ELF32 image");
    }
    let u16_at = |offset: usize| -> Result<u16> {
        Ok(u16::from_le_bytes(
            image
                .get(offset..offset + 2)
                .ok_or_else(|| anyhow!("truncated ELF"))?
                .try_into()?,
        ))
    };
    let u32_at = |offset: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(
            image
                .get(offset..offset + 4)
                .ok_or_else(|| anyhow!("truncated ELF"))?
                .try_into()?,
        ))
    };
    let section_offset = u32_at(0x20)? as usize;
    let entry_size = usize::from(u16_at(0x2E)?);
    let count = usize::from(u16_at(0x30)?);
    let mut usage = MemoryUsage { flash: 0, ram: 0 };
    for index in 0..count {
        let header = section_offset + index * entry_size;
        let kind = u32_at(header + 4)?;
        let flags = u32_at(header + 8)?;
        let size = u64::from(u32_at(header + 20)?);
        if flags & SHF_ALLOC == 0 {
            continue;
        }
        if kind != SHT_NOBITS {
            usage.flash += size;
        }
        if flags & SHF_WRITE != 0 {
            usage.ram += size;
        }
    }
    Ok(usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bleriot_shared::firmware::CargoProfile;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("bleriot-firmware-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pyocd_args() {
        let chip = Chip {
            pyocd_target: "py32f030x8",
            ..Chip::default()
        };
        let profile = PyOcdProfile {
            frequency_hz: 100_000,
            load_mode: Some(ConnectMode::UnderReset),
            rtt_mode: Some(ConnectMode::Attach),
            gdb_mode: Some(ConnectMode::Attach),
            ..PyOcdProfile::default()
        };
        assert_eq!(
            pyocd_load_args(&chip, &profile),
            [
                "load",
                "-t",
                "py32f030x8",
                "-f",
                "100000",
                "-M",
                "under-reset",
                "image.elf"
            ]
        );
        assert_eq!(
            pyocd_rtt_args(&chip, &profile),
            ["rtt", "-t", "py32f030x8", "-f", "100000", "-M", "attach"]
        );
        assert_eq!(
            pyocd_gdb_args(&chip, &profile),
            [
                "gdb",
                "--target",
                "py32f030x8",
                "-f",
                "100000",
                "-M",
                "attach",
                "--semihosting",
                "--persist"
            ]
        );
        assert_eq!(
            pyocd_rtt_args(&chip, &PyOcdProfile::default()),
            ["rtt", "-t", "py32f030x8"]
        );
    }

    #[test]
    fn safe_instance_names() {
        assert_eq!(safe_instance_name("basement/fan"), "basement%2Ffan");
        assert_eq!(safe_instance_name("basement.fan"), "basement.fan");
        assert_eq!(safe_instance_name("basement%2Ffan"), "basement%252Ffan");
        assert_ne!(
            safe_instance_name("basement/fan"),
            safe_instance_name("basement_fan")
        );
        assert_eq!(safe_instance_name(".."), "%2E%2E");
        assert_eq!(safe_instance_name("."), "%2E");
        assert_eq!(safe_instance_name(""), "default");
    }

    #[test]
    fn steps() {
        let cases = [
            (BuildOptions::default(), vec![Step::Build]),
            (
                BuildOptions {
                    disassembly: true,
                    ..Default::default()
                },
                vec![Step::Build, Step::Disassembly],
            ),
            (
                BuildOptions {
                    flash: true,
                    ..Default::default()
                },
                vec![Step::Build, Step::Flash],
            ),
            (
                BuildOptions {
                    rtt: true,
                    ..Default::default()
                },
                vec![Step::Build, Step::Rtt],
            ),
            (
                BuildOptions {
                    disassembly: true,
                    flash: true,
                    rtt: true,
                },
                vec![Step::Build, Step::Disassembly, Step::Flash, Step::Rtt],
            ),
            (
                BuildOptions {
                    flash: true,
                    rtt: true,
                    ..Default::default()
                },
                vec![Step::Build, Step::Flash, Step::Rtt],
            ),
        ];
        for (options, want) in cases {
            assert_eq!(build_steps(options), want, "{options:?}");
        }
    }

    fn sample_metadata(root: &Path) -> Value {
        serde_json::json!({
            "workspace_root": root,
            "packages": [
                {"name": "acme-fw", "source": null, "manifest_path": root.join("fw/Cargo.toml"),
                 "targets": [{"name": "acme_fw", "kind": ["lib"]}]},
                {"name": "bleriot-node", "source": "git+https://example.com/bleriot", "manifest_path": "/git/bleriot/lib/node/Cargo.toml",
                 "targets": [{"name": "bleriot_node", "kind": ["lib"]}]},
                {"name": "acme-spec", "source": null, "manifest_path": root.join("spec/Cargo.toml"),
                 "targets": [{"name": "acme_spec", "kind": ["lib"]}, {"name": "tool", "kind": ["bin"]}]},
            ]
        })
    }

    fn sample_request() -> Request {
        Request {
            instance_name: "test.node".into(),
            source: "fn main() {}\n".into(),
            config_crates: vec!["acme_spec".into()],
            manifest: Manifest {
                package: "acme-fw",
                cargo: CargoProfile {
                    features: &["chip-a"],
                    ..CargoProfile::default()
                },
                ..Manifest::default()
            },
            chip: Chip {
                rust_target: "thumbv6m-none-eabi",
                pyocd_target: "probe-target",
                ..Chip::default()
            },
            workspace_dir: None,
        }
    }

    #[test]
    fn dependencies_and_manifest() {
        let root = PathBuf::from("/site");
        let dependencies =
            resolve_dependencies(&sample_metadata(&root), &sample_request()).unwrap();
        let packages: Vec<&str> = dependencies
            .iter()
            .map(|dependency| dependency.package.as_str())
            .collect();
        assert_eq!(packages, ["acme-fw", "bleriot-node", "acme-spec"]);
        assert_eq!(dependencies[0].features, ["chip-a"]);
        let manifest = render_manifest(&sample_request(), &dependencies);
        assert!(
            manifest.contains("\"acme-fw\" = { path = \"/site/fw\", features = [\"chip-a\"] }"),
            "{manifest}"
        );
        assert!(
            manifest.contains("\"bleriot-node\" = { path = \"/git/bleriot/lib/node\" }"),
            "{manifest}"
        );
        assert!(manifest.contains("opt-level = \"s\""), "{manifest}");
        assert!(manifest.contains("\n[workspace]\n"), "{manifest}");
        let mut missing = sample_request();
        missing.config_crates = vec!["unknown_crate".into()];
        let err = resolve_dependencies(&sample_metadata(&root), &missing).unwrap_err();
        assert!(
            err.to_string().contains("config crate \"unknown_crate\""),
            "{err}"
        );
    }

    fn fake_tools(dir: &Path, root: &Path, log: &Path, tools: &[&str]) -> Tools {
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let metadata = sample_metadata(root).to_string().replace('\'', "'\\''");
        for tool in tools {
            let script = format!(
                "#!/bin/sh\nname=$(basename \"$0\")\nprintf '%s %s\\n' \"$name\" \"$*\" >> '{log}'\n\
                 case \"$name $1\" in\n\
                 \"cargo locate-project\") printf '%s\\n' '{root}/Cargo.toml' ;;\n\
                 \"cargo metadata\") printf '%s\\n' '{metadata}' ;;\n\
                 \"cargo build\") mkdir -p \"$CARGO_TARGET_DIR/$4/release\" && printf 'elf' > \"$CARGO_TARGET_DIR/$4/release/firmware\" ;;\n\
                 \"arm-none-eabi-objdump\"*) printf 'disassembly\\n' ;;\n\
                 esac\n",
                log = log.display(),
                root = root.display(),
            );
            let path = bin.join(tool);
            fs::write(&path, script).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path =
            std::env::join_paths([bin, PathBuf::from("/usr/bin"), PathBuf::from("/bin")]).unwrap();
        Tools { path: Some(path) }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn build_runs_each_requested_stage_once_in_order() {
        let dir = temp_dir("stages");
        let root = dir.join("site");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("Cargo.lock"), "# lock\n").unwrap();
        let log = dir.join("tools.log");
        let tools = fake_tools(
            &dir,
            &root,
            &log,
            &["cargo", "arm-none-eabi-objdump", "pyocd"],
        );
        let mut request = sample_request();
        request.workspace_dir = Some(root.clone());
        build_with(
            &tools,
            &request,
            BuildOptions {
                disassembly: true,
                flash: true,
                rtt: true,
            },
        )
        .unwrap();

        let calls: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        let want = [
            "cargo locate-project --workspace --message-format plain",
            "cargo metadata --format-version 1",
            "cargo build --release --target thumbv6m-none-eabi",
            "arm-none-eabi-objdump -dS image.elf",
            "pyocd load -t probe-target image.elf",
            "pyocd rtt -t probe-target",
        ];
        assert_eq!(calls, want);
        let build_dir = root.join(".bleriot/firmware/test.node");
        assert_eq!(mode(&root.join(".bleriot")), 0o700);
        assert_eq!(mode(&build_dir), 0o700);
        for file in [
            "Cargo.toml",
            "build.rs",
            "main.rs",
            "Cargo.lock",
            "image.elf",
            "disassembly.txt",
        ] {
            assert_eq!(mode(&build_dir.join(file)), 0o600, "{file}");
        }
        assert_eq!(
            fs::read_to_string(build_dir.join("main.rs")).unwrap(),
            "fn main() {}\n"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rtt_does_not_build_or_create_firmware_state() {
        let dir = temp_dir("rtt");
        let root = dir.join("site");
        fs::create_dir_all(&root).unwrap();
        let log = dir.join("tools.log");
        let tools = fake_tools(&dir, &root, &log, &["pyocd"]);
        let mut request = sample_request();
        request.workspace_dir = Some(root.clone());
        direct_tool(&tools, &request, pyocd_rtt_args).unwrap();
        assert_eq!(
            fs::read_to_string(&log).unwrap().trim(),
            "pyocd rtt -t probe-target"
        );
        assert!(
            !root.join(BUILD_STATE_DIR).exists(),
            "standalone RTT created firmware state"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_tool_is_reported() {
        let dir = temp_dir("missing");
        let tools = Tools {
            path: Some(dir.clone().into_os_string()),
        };
        let err = build_with(&tools, &sample_request(), BuildOptions::default()).unwrap_err();
        assert!(
            err.to_string()
                .contains("required tool \"cargo\" not found"),
            "{err}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    fn elf32(sections: &[(u32, u32, u32)]) -> Vec<u8> {
        let section_offset = 52usize;
        let mut image = vec![0u8; section_offset + 40 * sections.len()];
        image[..6].copy_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1]);
        image[0x20..0x24].copy_from_slice(&(section_offset as u32).to_le_bytes());
        image[0x2E..0x30].copy_from_slice(&40u16.to_le_bytes());
        image[0x30..0x32].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        for (index, (kind, flags, size)) in sections.iter().enumerate() {
            let header = section_offset + index * 40;
            image[header + 4..header + 8].copy_from_slice(&kind.to_le_bytes());
            image[header + 8..header + 12].copy_from_slice(&flags.to_le_bytes());
            image[header + 20..header + 24].copy_from_slice(&size.to_le_bytes());
        }
        image
    }

    #[test]
    fn memory_usage() {
        // .text, .rodata, .data, .bss, and a non-allocated debug section.
        let image = elf32(&[
            (1, 6, 1000),
            (1, 2, 200),
            (1, 3, 30),
            (8, 3, 400),
            (1, 0, 9999),
        ]);
        assert_eq!(
            elf_memory_usage(&image).unwrap(),
            MemoryUsage {
                flash: 1230,
                ram: 430
            }
        );
        assert!(elf_memory_usage(b"elf").is_err());
    }
}
