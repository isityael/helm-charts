//! CI commands shared by Helm lint, repository contracts and local hooks.
//! Built once using the pinned Rust image, without Cargo downloads.
mod forgejo;
mod helm;
mod image;
mod publication;
mod selection;

use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn run(cmd: &mut Command) -> Result<()> {
    let code = cmd.status()?;
    if code.success() {
        Ok(())
    } else {
        Err(format!("{} failed ({code})", cmd.get_program().to_string_lossy()).into())
    }
}
fn output(cmd: &mut Command) -> Result<String> {
    let out = cmd.output()?;
    if !out.status.success() {
        eprintln!("{}", String::from_utf8_lossy(&out.stderr));
        return Err(format!(
            "{} failed ({})",
            cmd.get_program().to_string_lossy(),
            out.status
        )
        .into());
    }
    Ok(String::from_utf8(out.stdout)?)
}

fn files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut list = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    list.sort();
    Ok(list)
}
fn artifacts(root: &Path, dir: &Path) -> Result<()> {
    for entry in files(dir)? {
        let path = entry.strip_prefix(root)?;
        if [".git", ".venv", "node_modules", ".ci/rendered"]
            .contains(&path.to_str().unwrap_or_default())
        {
            continue;
        }
        let kind = entry.symlink_metadata()?.file_type();
        if kind.is_dir() {
            artifacts(root, &entry)?;
        }
        if kind.is_file() && entry.file_name().unwrap() == ".DS_Store" {
            return Err(format!("Local cleanup artifact found: ./{}", path.display()).into());
        }
    }
    Ok(())
}

// Keep Deno in its own pinned runtime and render the actual chart input
// here, where the vetted Helm and yq executables are already available.
fn shim() -> Result<()> {
    let source =
        output(Command::new("helm").args(["template", "basic-memory", "charts/basic-memory"]))?;
    let mut yq=Command::new("yq")
        .args(["-e","-r",r#"select(.kind == "ConfigMap" and .metadata.name == "basic-memory-mcp-shim") | .data["shim.ts"]"#])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    yq.stdin
        .take()
        .ok_or("missing yq pipe")?
        .write_all(source.as_bytes())?;
    let result = yq.wait_with_output()?;
    if !result.status.success() || result.stdout.is_empty() {
        return Err("missing Basic Memory shim".into());
    }
    fs::write(".ci/bin/shim.ts", result.stdout)?;
    Ok(())
}

fn contracts() -> Result<()> {
    artifacts(Path::new("."), Path::new("."))?;
    shim()?;
    let selected = selection::changed()?;
    let all = selected.len() == selection::all()?.len();
    let mut ran = 0;
    let mut skipped = 0;
    for test in files(Path::new(".ci/tests"))? {
        if test.extension().is_none_or(|e| e != "sh") {
            continue;
        }
        let source = fs::read_to_string(&test)?;
        if all || selected.iter().any(|name| source.contains(name)) {
            run(Command::new("bash").arg(&test))?;
            ran += 1;
        } else {
            skipped += 1;
        }
    }
    println!("contracts: ran {ran}, skipped {skipped} unaffected");
    Ok(())
}

fn manifests(tool: &str) -> Result<()> {
    let dir = Path::new(".ci/rendered");
    let mut docs = if dir.try_exists()? {
        files(dir)?
    } else {
        Vec::new()
    };
    docs.retain(|p| p.extension().is_some_and(|e| e == "yaml"));
    if docs.is_empty() {
        println!("No rendered charts.");
        return Ok(());
    }
    match tool {
        "kubeconform" => run(Command::new(tool).args(["-strict","-summary","-ignore-missing-schemas","-schema-location","default","-schema-location","https://raw.githubusercontent.com/datreeio/CRDs-catalog/main/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json"]).args(docs)),
        "kube-linter" => run(Command::new(tool).args(["lint",".ci/rendered","--config",".kube-linter.yaml"])),
        _ => Err("unsupported validation tool".into())
    }
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, action] if cmd=="image" => image::publish(action),
        [cmd] if cmd=="harbor-check" => forgejo::harbor_check(),
        [cmd] if cmd=="harbor-tag" => forgejo::release(true),
        [cmd] if cmd=="tag" => forgejo::release(false),
        [cmd] if cmd=="publish" => publication::publish(),
        [cmd] if cmd=="artifacthub" => publication::artifacthub(),
        [cmd] if cmd=="render-shim" => shim(),
        [cmd] if cmd=="bump"=>selection::bump(false),
        [cmd, root] if cmd=="bump" && root=="--root"=>selection::bump(true),
        [cmd] if cmd=="contracts" => contracts(),
        [cmd] if cmd=="kubeconform" || cmd=="kube-linter" => manifests(cmd),
        [cmd] if cmd=="changed" => {for c in selection::changed()? { println!("{c}"); } Ok(())}
        [cmd] if cmd=="deps-update" => helm::update(),
        [cmd, charts @ ..] if cmd=="deps-check" => helm::check(&selection::explicit(charts)?),
        [cmd, charts @ ..] if cmd=="lint" => helm::lint(charts),
        _ => Err("usage: chart-ci harbor-check|harbor-tag|tag|publish|artifacthub|bump [--root]|contracts|render-shim|kubeconform|kube-linter|changed|deps-update|deps-check [charts...]|lint [--staged|charts...]".into()),
    }
}

#[test]
fn ignores_build_outputs_but_includes_ignored_local_files() -> Result<()> {
    let tmp = helm::Work::new()?;
    for dir in [".git", ".venv", "node_modules", ".ci/rendered"] {
        fs::create_dir_all(tmp.0.join(dir))?;
        fs::write(tmp.0.join(dir).join(".DS_Store"), [])?;
    }
    artifacts(&tmp.0, &tmp.0)?;
    fs::write(tmp.0.join(".gitignore"), ".DS_Store\n")?;
    fs::write(tmp.0.join(".ci/.DS_Store"), [])?;
    assert!(
        artifacts(&tmp.0, &tmp.0)
            .unwrap_err()
            .to_string()
            .contains("./.ci/.DS_Store")
    );
    Ok(())
}
