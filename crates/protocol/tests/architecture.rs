use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

const MAX_LINES: usize = 1_500;
const MAX_FILES_PER_DIRECTORY: usize = 12;
const CODE_EXTENSIONS: &[&str] = &[
    "rs", "sh", "bash", "zsh", "ps1", "psm1", "bat", "cmd", "py", "js", "mjs", "cjs", "ts", "tsx",
    "jsx", "html", "css", "sql", "c", "h", "cc", "cpp", "hpp", "m", "mm", "swift",
];

fn workspace_root() -> io::Result<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
}

fn check_directory(
    root: &Path,
    directory: &Path,
    build_dirs: &[PathBuf],
    violations: &mut Vec<String>,
) -> io::Result<()> {
    let mut file_count = 0;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() && entry.file_name() != ".git" && !build_dirs.contains(&path) {
            check_directory(root, &path, build_dirs, violations)?;
        } else if kind.is_file()
            && path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| CODE_EXTENSIONS.contains(&extension))
        {
            file_count += 1;
            let contents = fs::read(&path)?;
            let lines = contents.split_inclusive(|byte| *byte == b'\n').count();
            if lines > MAX_LINES {
                let relative = path.strip_prefix(root).unwrap_or(&path);
                violations.push(format!(
                    "{} 有 {lines} 行，上限 {MAX_LINES}",
                    relative.display()
                ));
            }
        }
    }
    if file_count > MAX_FILES_PER_DIRECTORY {
        let relative = directory.strip_prefix(root).unwrap_or(directory);
        let label = if relative.as_os_str().is_empty() {
            "wordtts-rust/".to_owned()
        } else {
            format!("{}/", relative.display())
        };
        violations.push(format!(
            "{label} 有 {file_count} 个直属代码文件，上限 {MAX_FILES_PER_DIRECTORY}"
        ));
    }
    Ok(())
}

#[test]
fn source_files_fit_directory_limits() -> Result<(), Box<dyn Error>> {
    let root = workspace_root()?;
    let target = workspace_metadata(&root)?.target_directory;
    let build_dirs = [root.join("target"), target.canonicalize().unwrap_or(target)];
    let mut violations = Vec::new();
    check_directory(&root, &root, &build_dirs, &mut violations)?;
    violations.sort_unstable();
    assert!(violations.is_empty(), "\n{}", violations.join("\n"));
    Ok(())
}

#[derive(Deserialize)]
struct Metadata {
    target_directory: PathBuf,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    kind: Option<String>,
    path: Option<PathBuf>,
}

fn workspace_metadata(root: &Path) -> Result<Metadata, Box<dyn Error>> {
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--locked",
            "--offline",
            "--no-deps",
            "--format-version=1",
        ])
        .current_dir(root)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn desktop_and_server_depend_only_on_the_protocol_locally() -> Result<(), Box<dyn Error>> {
    let root = workspace_root()?;
    let metadata = workspace_metadata(&root)?;
    let crate_names = BTreeSet::from([
        "wordtts-desktop",
        "wordtts-protocol",
        "wordtts-server",
        "wordtts-setup",
    ]);
    assert_eq!(
        metadata
            .packages
            .iter()
            .map(|package| package.name.as_str())
            .collect::<BTreeSet<_>>(),
        crate_names,
        "变更工作区 crate 时同步更新架构规范和依赖检查",
    );

    let protocol_path = root.join("crates/protocol").canonicalize()?;
    for package in &metadata.packages {
        let name = package.name.as_str();
        let mut uses_protocol = false;
        for dependency in &package.dependencies {
            let dependency_name = dependency.name.as_str();
            if dependency.path.is_some() || crate_names.contains(dependency_name) {
                let path = dependency.path.as_ref().map(fs::canonicalize).transpose()?;
                assert!(
                    name != "wordtts-protocol"
                        && dependency_name == "wordtts-protocol"
                        && path.as_ref() == Some(&protocol_path),
                    "{name} 不能依赖 {dependency_name}，请通过共享协议和 HTTP 交互",
                );
                uses_protocol = true;
            }
            match name {
                "wordtts-protocol" if dependency.kind.as_deref() != Some("dev") => assert!(
                    ["directories", "serde", "uuid"].contains(&dependency_name),
                    "{dependency_name} 应放在实际使用它的前端或后端 crate",
                ),
                "wordtts-desktop" => assert_ne!(dependency_name, "axum", "HTTP 服务属于后端"),
                "wordtts-server" => assert_ne!(dependency_name, "gpui", "GPUI 属于桌面端"),
                _ => {}
            }
        }
        // 安装器只负责拉起静默安装，不参与业务协议。
        if !matches!(name, "wordtts-protocol" | "wordtts-setup") {
            assert!(uses_protocol, "{name} 应依赖工作区的共享协议");
        }
    }
    Ok(())
}
