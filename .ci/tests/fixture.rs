//! Local command doubles used only by the integration tests. No network I/O.
//! Require an isolated test directory, and never print SQL or credentials.
use std::{
    env, fs,
    io::{Read, Write},
    path::Path,
    process,
};

fn append(path: &Path, line: &str) {
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .unwrap(),
        "{line}"
    )
    .unwrap();
}

fn login() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    assert!(env::var_os("FORGEJO_PACKAGE_TOKEN").is_none());
    assert!(input == "fixture\n" || input == format!("{}\n", " ".repeat(65536)));
}

fn sql(args: &[&str], root: &Path) {
    let query = args
        .windows(2)
        .find(|a| matches!(a[0], "-c" | "-Atc"))
        .unwrap()[1];
    let action = if query.starts_with("SELECT 1 FROM pg_roles") {
        let role = query
            .split_once("rolname='")
            .unwrap()
            .1
            .split('\'')
            .next()
            .unwrap();
        if root.join(format!("role-{role}")).is_file() {
            println!("1")
        }
        return;
    } else if let Some(data) = query.strip_prefix("CREATE ROLE ") {
        let role = data.split_whitespace().next().unwrap().trim_matches('"');
        assert!(
            role.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        );
        fs::File::create_new(root.join(format!("role-{role}"))).unwrap();
        if role == "ci_nopassword" {
            assert!(query.ends_with(" NOLOGIN;"))
        }
        if role == "ci_app" {
            assert!(query.contains(" LOGIN PASSWORD "))
        }
        if query.contains(" PASSWORD ") {
            "create-password"
        } else {
            "create-role"
        }
    } else if query.starts_with("SELECT 1 FROM pg_database") {
        if root.join("database").is_file() {
            println!("1")
        }
        return;
    } else if query.starts_with("CREATE DATABASE ") {
        fs::File::create_new(root.join("database")).unwrap();
        "create-database"
    } else if ["CREATE OR REPLACE FUNCTION ", "REVOKE ", "GRANT "]
        .iter()
        .any(|s| query.starts_with(s))
    {
        "pooler-auth"
    } else {
        panic!("unexpected SQL operation")
    };
    append(&root.join("actions"), action);
}

fn main() {
    let root = env::var("CHART_FIXTURE").unwrap();
    let root = Path::new(&root);
    assert!(root.is_absolute() && root.join("test.marker").is_file());
    let args: Vec<_> = env::args().collect();
    let command = Path::new(&args[0]).file_name().unwrap().to_str().unwrap();
    let args: Vec<_> = args[1..].iter().map(String::as_str).collect();
    match command {
        "psql" => return sql(&args, root),
        "pg_isready" => return,
        "valkey-cli" => return valkey(&args, &env::var("FIXTURE_MODE").unwrap()),
        "nc" => return sentinel(&args, &env::var("FIXTURE_MODE").unwrap()),
        "git" => process::exit(127),
        _ => {}
    }
    append(
        &root.join("calls"),
        &format!("{command} {}", args.join(" ")),
    );
    let mode = env::var("FIXTURE_MODE").unwrap_or_default();
    match (command, args.as_slice()) {
        ("helm", ["repo", "list"]) => {
            println!("NAME URL\nrepo-0 https://bjw-s-labs.github.io/helm-charts")
        }
        ("helm", ["repo", "add", name, _]) => assert_ne!(*name, "repo-0"),
        ("helm", ["repo", "update"]) => {}
        ("helm", ["dependency", "list", _]) => {
            assert_ne!(mode, "publish-only");
            let status = if mode == "wrong" {
                "wrong version"
            } else {
                "ok"
            };
            println!("NAME VERSION REPOSITORY STATUS\nchild 1.0.0 repo {status}");
        }
        ("helm", ["dependency", "build", dir, "--skip-refresh"]) => {
            assert_ne!(mode, "publish");
            if mode == "lock" {
                fs::write(Path::new(dir).join("Chart.lock"), "changed").unwrap()
            }
            if mode == "archive" {
                fs::write(Path::new(dir).join("charts/child-1.0.0.tgz"), "republished").unwrap()
            }
        }
        ("helm", ["dependency", "update", dir]) => {
            fs::write(Path::new(dir).join("charts/child-1.0.0.tgz"), "updated").unwrap()
        }
        ("helm", ["lint", ..] | ["template", ..]) => {}
        ("helm", ["registry", "login", ..]) | ("oras", ["login", ..]) => login(),
        ("helm", ["show", "chart", ..]) => {
            if mode == "existing" {
                return;
            }
            if mode == "denied" {
                eprintln!("denied")
            } else {
                eprintln!("chart not found")
            }
            process::exit(1)
        }
        ("helm", ["package", ..]) => {
            println!("Successfully packaged chart and saved it to: /tmp/demo-1.2.3.tgz")
        }
        ("helm", ["push", ..]) => eprintln!("Digest: sha256:{}", "a".repeat(64)),
        ("cosign", ["version"] | ["sign", ..]) => {}
        ("oras", ["push", target, "--config", _, layer]) => {
            let file = layer.split_once(':').unwrap().0;
            assert!(Path::new(file).is_relative());
            fs::copy(
                file,
                root.join(format!("{}.yml", target.rsplit('/').next().unwrap())),
            )
            .unwrap();
        }
        _ => panic!("unexpected fixture command {command}"),
    }
}

fn valkey(args: &[&str], scenario: &str) {
    if args.contains(&"CKQUORUM") {
        println!(
            "{}",
            if scenario == "quorum" {
                "NOQUORUM"
            } else {
                "OK"
            }
        );
    } else if args.contains(&"primary") {
        println!("master_repl_offset:100");
    } else if scenario == "primary" {
        println!("role:master\nconnected_slaves:0\nmaster_failover_state:no-failover");
    } else if scenario == "down" {
        println!("role:slave\nmaster_link_status:down\nmaster_sync_in_progress:0");
    } else {
        println!(
            "role:slave\nmaster_link_status:up\nmaster_sync_in_progress:0\nmaster_host:primary\nmaster_port:6379\nslave_repl_offset:{}",
            if scenario == "stale" { 99 } else { 100 }
        );
    }
}
fn sentinel(args: &[&str], scenario: &str) {
    let mut query = String::new();
    std::io::stdin().read_to_string(&mut query).unwrap();
    let master = "cache-valkey-ha-0.cache-valkey-ha-headless.default.svc.cluster.local";
    if query.starts_with("SENTINEL") {
        if scenario == "unavailable" || (scenario == "minority" && args[2] != master) {
            process::exit(1)
        }
        let target = if scenario == "stale" {
            "another-primary"
        } else {
            master
        };
        print!("*2\r\n$80\r\n{target}\r\n$4\r\n6379\r\n");
    } else {
        assert!(query.starts_with("INFO replication"));
        let role = if scenario == "replica" {
            "slave"
        } else {
            "master"
        };
        print!("role:{role}\r\nconnected_slaves:0\r\nmaster_failover_state:no-failover\r\n");
    }
}
