use crate::config::home_dir;
use crate::git::find_git_root;
use crate::model::PortOwner;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

const ALLOWED_FALLBACK_PROCESS_NAMES: &[&str] = &[
    "air",
    "beam.smp",
    "bun",
    "bun.exe",
    "deno",
    "elixir",
    "erl",
    "go",
    "gunicorn",
    "java",
    "mix",
    "node",
    "node.exe",
    "php",
    "puma",
    "python",
    "python3",
    "reflex",
    "ruby",
    "uvicorn",
];

const RUNTIMES: &[&str] = &[
    "node",
    "node.exe",
    "bun",
    "bun.exe",
    "deno",
    "python",
    "python3",
    "ruby",
    "php",
    "java",
    "electron",
    "sh",
    "bash",
    "zsh",
    "fish",
    "env",
];

const IGNORED_DIRS: &[&str] = &[
    "_build",
    "build",
    "tmp",
    "dist",
    "deps",
    "var",
    "bin",
    "sbin",
    "lib",
    "libexec",
    "node_modules",
];

const SCRIPT_EXTENSIONS: &[&str] = &["js", "cjs", "mjs", "ts", "tsx", "py", "rb", "php", "jar"];

const GENERIC_ENTRY_STEMS: &[&str] = &["index", "main", "server", "app", "__main__"];

const RUNTIME_SWITCHES: &[&str] = &[
    "--",
    "--inspect",
    "--inspect-brk",
    "--enable-source-maps",
    "--no-warnings",
    "--trace-warnings",
    "--watch",
    "--test",
    "-u",
    "-B",
    "-E",
    "-s",
    "-S",
    "-I",
    "-O",
    "-OO",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub name: String,
    pub bundle_id: String,
    pub path: String,
}

impl Application {
    pub fn is_runtime_launcher(&self) -> bool {
        let stem = Path::new(&self.path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        is_runtime(stem)
    }

    pub fn owns(&self, executable_or_script: &str) -> bool {
        let prefix_match = executable_or_script
            .strip_prefix(&self.path)
            .is_some_and(|rest| rest.starts_with('/'));
        if prefix_match {
            return true;
        }
        let support_seg = format!("/Library/Application Support/{}/", self.bundle_id);
        executable_or_script.contains(&support_seg)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchService {
    pub label: String,
    pub arguments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessCommand {
    pub parent_pid: i32,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScriptTarget {
    pub path: Option<String>,
    pub module: Option<String>,
}

pub fn is_runtime(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if RUNTIMES.contains(&lower.as_str()) {
        return true;
    }
    if let Some(suffix) = lower.strip_prefix("python") {
        return !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit() || c == '.');
    }
    false
}

pub fn is_docker_process(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("docker") || lower.starts_with("com.dock") || lower.starts_with("vpnkit")
}

pub fn is_meaningful_directory_name(name: &str) -> bool {
    !name.is_empty() && name != "/" && !name.starts_with('.') && !IGNORED_DIRS.contains(&name)
}

pub fn should_keep_fallback_process(process_name: &str, cwd: Option<&str>) -> bool {
    let lower = process_name.to_ascii_lowercase();
    if ALLOWED_FALLBACK_PROCESS_NAMES.contains(&lower.as_str()) {
        return true;
    }
    if is_docker_process(&lower) {
        return true;
    }
    if let Some(suffix) = lower.strip_prefix("python")
        && suffix.chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        return true;
    }
    if let Some(cwd) = cwd
        && let Some(base) = Path::new(cwd).file_name().and_then(|s| s.to_str())
        && is_meaningful_directory_name(base)
        && ALLOWED_FALLBACK_PROCESS_NAMES.contains(&base.to_ascii_lowercase().as_str())
    {
        return true;
    }
    false
}

pub fn is_naming_boundary(path: &str) -> bool {
    if matches!(
        path,
        "/" | "/Users"
            | "/opt/homebrew"
            | "/usr/local"
            | "/usr/local/Homebrew"
            | "/System"
            | "/Library"
    ) {
        return true;
    }
    if let Some(home) = home_dir()
        && path == home.to_string_lossy()
    {
        return true;
    }
    false
}

pub fn normalize_path(path: &str) -> String {
    let mut out = PathBuf::new();
    for comp in Path::new(path).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    let s = out.to_string_lossy().into_owned();
    if s.is_empty() { "/".to_string() } else { s }
}

pub fn is_infrastructure(path: &str) -> bool {
    let norm = normalize_path(path);
    if matches!(
        norm.as_str(),
        "/" | "/Users" | "/tmp" | "/private/tmp" | "/var" | "/private/var"
    ) {
        return true;
    }
    if let Some(home) = home_dir()
        && norm == home.to_string_lossy()
    {
        return true;
    }
    for prefix in ["/opt/homebrew", "/usr/local", "/usr/bin", "/System", "/Library"] {
        if norm == prefix
            || norm
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
        {
            return true;
        }
    }
    false
}

/// Inspect the outermost `.app` bundle enclosing `path`, reading its `Info.plist`.
pub fn enclosing_application(path: &str) -> Option<Application> {
    let mut bundle_path = PathBuf::new();
    let mut found = false;
    for comp in Path::new(path).components() {
        bundle_path.push(comp.as_os_str());
        if let Component::Normal(seg) = comp
            && seg.to_string_lossy().ends_with(".app")
        {
            found = true;
            break;
        }
    }
    if !found {
        return None;
    }

    let stem = bundle_path.file_stem()?.to_str()?;
    if is_runtime(stem) {
        return None;
    }

    let info_plist = bundle_path.join("Contents").join("Info.plist");
    let val = plist::Value::from_file(&info_plist).ok()?;
    let dict = val.as_dictionary()?;
    let bundle_id = dict.get("CFBundleIdentifier")?.as_string()?.to_string();
    let name = dict
        .get("CFBundleDisplayName")
        .and_then(|v| v.as_string())
        .or_else(|| dict.get("CFBundleName").and_then(|v| v.as_string()))
        .unwrap_or(stem)
        .to_string();

    Some(Application {
        name,
        bundle_id,
        path: bundle_path.to_string_lossy().into_owned(),
    })
}

pub fn parse_launchctl_pids(output: &str) -> HashMap<String, i32> {
    let mut running = HashMap::new();
    for line in output.lines() {
        let mut parts = line.split_whitespace();
        let Some(pid_str) = parts.next() else {
            continue;
        };
        let Some(_status) = parts.next() else {
            continue;
        };
        let Some(label) = parts.next() else {
            continue;
        };
        if parts.next().is_some() {
            continue;
        }
        if let Ok(pid) = pid_str.parse::<i32>()
            && pid > 0
        {
            running.insert(label.to_string(), pid);
        }
    }
    running
}

fn extract_xml_plist_label(xml: &str) -> Option<&str> {
    let key_pos = xml.find("<key>Label</key>")?;
    let after_key = &xml[key_pos + "<key>Label</key>".len()..];
    let open = after_key.find("<string>")?;
    let rest = &after_key[open + "<string>".len()..];
    let close = rest.find("</string>")?;
    Some(rest[..close].trim())
}

#[derive(Default)]
pub struct LaunchPlistCache;

impl LaunchPlistCache {
    pub fn default_directories() -> Vec<PathBuf> {
        let mut dirs = Vec::with_capacity(3);
        if let Some(home) = home_dir() {
            dirs.push(home.join("Library").join("LaunchAgents"));
        }
        dirs.push(PathBuf::from("/Library/LaunchAgents"));
        dirs.push(PathBuf::from("/Library/LaunchDaemons"));
        dirs
    }

    pub fn services_for_launchctl(
        &mut self,
        launchctl_output: &str,
        directories: &[PathBuf],
    ) -> HashMap<i32, LaunchService> {
        let running = parse_launchctl_pids(launchctl_output);
        if running.is_empty() {
            return HashMap::new();
        }

        let mut services = HashMap::new();
        for dir in directories {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("plist") {
                    continue;
                }
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                // Fast pre-filter for XML plists: avoid building a plist DOM tree unless
                // the file's Label is actually running in `launchctl list`.
                if !bytes.starts_with(b"bplist")
                    && let Ok(text) = std::str::from_utf8(&bytes)
                    && let Some(label) = extract_xml_plist_label(text)
                    && !running.contains_key(label)
                {
                    continue;
                }
                if let Ok(val) = plist::Value::from_reader(std::io::Cursor::new(&bytes))
                    && let Some(dict) = val.as_dictionary()
                    && let Some(label) = dict.get("Label").and_then(|v| v.as_string())
                    && let Some(&pid) = running.get(label)
                {
                    let args = if let Some(arr) =
                        dict.get("ProgramArguments").and_then(|v| v.as_array())
                    {
                        arr.iter()
                            .filter_map(|v| v.as_string().map(str::to_string))
                            .collect()
                    } else if let Some(prog) = dict.get("Program").and_then(|v| v.as_string()) {
                        vec![prog.to_string()]
                    } else {
                        Vec::new()
                    };
                    services.insert(
                        pid,
                        LaunchService {
                            label: label.to_string(),
                            arguments: args,
                        },
                    );
                }
            }
        }

        services
    }
}

pub fn find_ancestor_service<'a>(
    pid: i32,
    commands: &HashMap<i32, ProcessCommand>,
    services: &'a HashMap<i32, LaunchService>,
) -> Option<&'a LaunchService> {
    let mut current = pid;
    let mut visited = HashSet::new();
    while current > 1 && visited.insert(current) {
        if let Some(svc) = services.get(&current) {
            return Some(svc);
        }
        match commands.get(&current) {
            Some(cmd) => current = cmd.parent_pid,
            None => break,
        }
    }
    None
}

pub fn script_target(arguments: &[String], cwd: Option<&str>) -> ScriptTarget {
    let Some(program) = arguments.first() else {
        return ScriptTarget::default();
    };
    let prog_name = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    if !is_runtime(prog_name) {
        return ScriptTarget::default();
    }

    let mut index = 1;
    while index < arguments.len() {
        let arg = &arguments[index];
        if matches!(arg.as_str(), "-e" | "--eval" | "-p" | "--print" | "-c")
            || arg.starts_with("--eval=")
            || arg.starts_with("--print=")
        {
            return ScriptTarget::default();
        }
        if arg == "-m" {
            return ScriptTarget {
                path: None,
                module: arguments.get(index + 1).cloned(),
            };
        }
        if matches!(
            arg.as_str(),
            "-r" | "--require" | "--import" | "--loader" | "--experimental-loader"
        ) {
            index += 2;
            continue;
        }
        if arg.starts_with('-') {
            if RUNTIME_SWITCHES.contains(&arg.as_str()) || arg.contains('=') {
                index += 1;
                continue;
            }
            return ScriptTarget::default();
        }

        let resolved = if arg.starts_with('/') {
            normalize_path(arg)
        } else if let Some(cwd) = cwd {
            normalize_path(&format!("{cwd}/{arg}"))
        } else {
            return ScriptTarget::default();
        };

        let p = Path::new(&resolved);
        let has_script_ext = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| SCRIPT_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
        let is_existing_file = arg.contains('/') && p.is_file();

        if has_script_ext || is_existing_file {
            return ScriptTarget {
                path: Some(resolved),
                module: None,
            };
        }
        return ScriptTarget::default();
    }

    ScriptTarget::default()
}

pub fn package_owner(from: &str) -> Option<PortOwner> {
    let mut dir = PathBuf::from(from);
    loop {
        let dir_str = dir.to_string_lossy();
        if is_naming_boundary(&dir_str) {
            return None;
        }
        let pkg_file = dir.join("package.json");
        if let Ok(bytes) = fs::read(&pkg_file)
            && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(name) = val.get("name").and_then(|v| v.as_str())
            && !name.is_empty()
        {
            return Some(PortOwner {
                name: name.to_string(),
                id: format!("package:{dir_str}"),
                project_root: None,
            });
        }
        if dir.join(".git").exists() {
            break;
        }
        if !dir.pop() {
            break;
        }
    }
    None
}

pub fn resolve_owner(
    process_name: &str,
    title: Option<&str>,
    executable: Option<&str>,
    arguments: &[String],
    cwd: Option<&str>,
    applications: &[Application],
    service: Option<&LaunchService>,
) -> PortOwner {
    let target = script_target(arguments, cwd);
    let source_dir_buf: Option<String> = target
        .path
        .as_deref()
        .and_then(|p| Path::new(p).parent())
        .map(|p| p.to_string_lossy().into_owned());
    let source_dir = source_dir_buf.as_deref().or(cwd);

    let project_root = source_dir.and_then(find_git_root);
    let project_root_str = project_root
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let package = source_dir.and_then(package_owner);

    let mut paths: Vec<&str> = Vec::with_capacity(2);
    if let Some(exe) = executable {
        paths.push(exe);
    }
    if let Some(tp) = target.path.as_deref() {
        paths.push(tp);
    }

    let mut sorted_apps: Vec<&Application> = applications.iter().collect();
    sorted_apps.sort_by_key(|a| a.path.len());

    let matched_app: Option<Application> = sorted_apps
        .into_iter()
        .find(|app| !app.is_runtime_launcher() && paths.iter().any(|p| app.owns(p)))
        .cloned()
        .or_else(|| paths.iter().find_map(|p| enclosing_application(p)));

    let independent_script = target
        .path
        .as_deref()
        .is_some_and(|p| matched_app.as_ref().is_some_and(|app| !app.owns(p)));
    let independent_project = project_root_str
        .as_deref()
        .is_some_and(|root| matched_app.as_ref().is_some_and(|app| !app.owns(root)));

    if let Some(app) = matched_app
        && !independent_script
        && !independent_project
    {
        return PortOwner {
            name: app.name,
            id: format!("app:{}", app.bundle_id),
            project_root: None,
        };
    }

    if let Some(svc) = service {
        for prefix in ["homebrew.mxcl.", "sh.brew."] {
            if let Some(formula) = svc.label.strip_prefix(prefix) {
                let name = if formula == "omlx" {
                    "oMLX".to_string()
                } else {
                    formula.to_string()
                };
                return PortOwner {
                    name,
                    id: format!("homebrew:{formula}"),
                    project_root: None,
                };
            }
        }
        let svc_target = script_target(&svc.arguments, cwd);
        let program = svc
            .arguments
            .first()
            .and_then(|s| Path::new(s).file_name())
            .and_then(|s| s.to_str());
        let svc_pkg = svc_target
            .path
            .as_deref()
            .and_then(|p| Path::new(p).parent())
            .and_then(|p| package_owner(&p.to_string_lossy()));
        let name = svc_pkg
            .map(|p| p.name)
            .or(svc_target.module)
            .or_else(|| {
                svc_target.path.as_deref().and_then(|p| {
                    Path::new(p)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(str::to_string)
                })
            })
            .or_else(|| program.filter(|p| !is_runtime(p)).map(str::to_string))
            .unwrap_or_else(|| svc.label.clone());
        return PortOwner {
            name,
            id: format!("launchd:{}", svc.label),
            project_root: None,
        };
    }

    if let Some(mut pkg) = package {
        pkg.project_root = project_root_str;
        return pkg;
    }

    if let Some(root) = project_root
        && let Some(root_str) = project_root_str
    {
        let name = root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&root_str)
            .to_string();
        return PortOwner {
            name,
            id: format!("project:{root_str}"),
            project_root: Some(root_str),
        };
    }

    if is_docker_process(process_name) {
        return PortOwner {
            name: "Docker".to_string(),
            id: "runtime:docker".to_string(),
            project_root: None,
        };
    }

    if let Some(module) = target.module {
        return PortOwner {
            id: format!("module:{module}"),
            name: module,
            project_root: None,
        };
    }

    if let Some(path) = target.path {
        let p = Path::new(&path);
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let dir = p
            .parent()
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let name = if GENERIC_ENTRY_STEMS.contains(&stem) && is_meaningful_directory_name(dir) {
            dir.to_string()
        } else {
            stem.to_string()
        };
        return PortOwner {
            name,
            id: format!("script:{path}"),
            project_root: None,
        };
    }

    if let Some(cwd) = cwd
        && !is_infrastructure(cwd)
        && let Some(base) = Path::new(cwd).file_name().and_then(|s| s.to_str())
        && is_meaningful_directory_name(base)
    {
        return PortOwner {
            name: base.to_string(),
            id: format!("directory:{cwd}"),
            project_root: None,
        };
    }

    let exe_name = executable
        .and_then(|e| Path::new(e).file_name())
        .and_then(|s| s.to_str())
        .unwrap_or(process_name);
    let process_title = title.filter(|v| {
        !v.contains('/') && !v.chars().any(char::is_whitespace) && !is_runtime(v)
    });
    let fallback = process_title.unwrap_or(exe_name);
    let lower = fallback.to_ascii_lowercase();
    let name = if lower == "node" {
        "Node".to_string()
    } else if lower.starts_with("python") {
        "Python".to_string()
    } else {
        fallback.to_string()
    };

    PortOwner {
        name,
        id: format!("executable:{}", executable.unwrap_or(process_name)),
        project_root: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ActivePort;

    fn resolve(
        name: &str,
        title: Option<&str>,
        executable: Option<&str>,
        arguments: &[&str],
        cwd: Option<&str>,
        apps: &[Application],
        service: Option<&LaunchService>,
    ) -> PortOwner {
        let args: Vec<String> = arguments.iter().map(|s| s.to_string()).collect();
        resolve_owner(name, title, executable, &args, cwd, apps, service)
    }

    #[test]
    fn identifies_bundled_app_and_helper() {
        let app = Application {
            name: "Example Studio".into(),
            bundle_id: "org.example.studio".into(),
            path: "/Applications/Example Studio.app".into(),
        };
        let exe = format!("{}/Contents/Frameworks/Helper.app/Contents/MacOS/node", app.path);
        let owner = resolve("node", None, Some(&exe), &["node"], Some("/"), &[app], None);
        assert_eq!(owner.name, "Example Studio");
        assert_eq!(owner.id, "app:org.example.studio");
        assert_eq!(owner.project_root, None);
    }

    #[test]
    fn outer_app_wins_over_helper() {
        let app = Application {
            name: "Example Studio".into(),
            bundle_id: "org.example.studio".into(),
            path: "/Applications/Example Studio.app".into(),
        };
        let helper = Application {
            name: "Example Helper".into(),
            bundle_id: "org.example.helper".into(),
            path: format!("{}/Contents/Helper.app", app.path),
        };
        let exe = format!("{}/Contents/MacOS/node", helper.path);
        let owner = resolve(
            "node",
            None,
            Some(&exe),
            &["node"],
            Some("/"),
            &[helper, app],
            None,
        );
        assert_eq!(owner.name, "Example Studio");
    }

    #[test]
    fn identifies_raycast_from_app_support_runtime() {
        let app = Application {
            name: "Raycast".into(),
            bundle_id: "com.raycast.macos".into(),
            path: "/Applications/Raycast.app".into(),
        };
        let home = home_dir().unwrap();
        let exe = format!(
            "{}/Library/Application Support/com.raycast.macos/node/runtime/bin/node",
            home.display()
        );
        let owner = resolve("node", None, Some(&exe), &["node"], Some("/"), &[app], None);
        assert_eq!(owner.name, "Raycast");
        assert_eq!(owner.id, "app:com.raycast.macos");
    }

    #[test]
    fn does_not_hide_by_title_alone() {
        let owner = resolve(
            "node",
            Some("Raycast Backend"),
            Some("/opt/homebrew/bin/node"),
            &["node"],
            Some("/"),
            &[],
            None,
        );
        assert_eq!(owner.name, "Node");
        assert_ne!(owner.id, "app:com.raycast.macos");
        let port = ActivePort {
            port: 8000,
            pid: 1,
            project_name: "oMLX".into(),
            branch: String::new(),
            start_time_secs: None,
            owner_id: Some(owner.id),
        };
        assert!(!port.is_hidden_service(&[]));
    }

    #[test]
    fn canonicalizes_homebrew_services() {
        for label in ["homebrew.mxcl.omlx", "sh.brew.omlx"] {
            let svc = LaunchService {
                label: label.into(),
                arguments: vec!["/opt/homebrew/opt/omlx/bin/omlx".into(), "serve".into()],
            };
            let owner = resolve(
                "Python",
                None,
                Some("/opt/homebrew/bin/python3"),
                &["python3"],
                Some("/"),
                &[],
                Some(&svc),
            );
            assert_eq!(owner.name, "oMLX");
            assert_eq!(owner.id, "homebrew:omlx");
            assert_eq!(owner.project_root, None);
        }
        let redis = LaunchService {
            label: "sh.brew.redis".into(),
            arguments: vec!["/opt/homebrew/opt/redis/bin/redis-server".into()],
        };
        let other = resolve("redis", None, None, &[], Some("/"), &[], Some(&redis));
        assert_eq!(other.name, "redis");
        assert_eq!(other.id, "homebrew:redis");
    }

    #[test]
    fn python_launcher_does_not_override_service() {
        let python = Application {
            name: "omlx-server".into(),
            bundle_id: "org.python.python".into(),
            path: "/opt/homebrew/Python.app".into(),
        };
        let svc = LaunchService {
            label: "sh.brew.omlx".into(),
            arguments: vec!["omlx".into(), "serve".into()],
        };
        let exe = format!("{}/Contents/MacOS/Python", python.path);
        let owner = resolve(
            "Python",
            None,
            Some(&exe),
            &["python"],
            Some("/"),
            &[python],
            Some(&svc),
        );
        assert_eq!(owner.name, "oMLX");
        assert_eq!(owner.id, "homebrew:omlx");
    }

    #[test]
    fn shell_wrapped_and_script_launch_agents() {
        let svc = LaunchService {
            label: "com.opencodex.proxy".into(),
            arguments: vec!["/bin/sh".into(), "-c".into(), "exec secret-command".into()],
        };
        let owner = resolve("node", None, None, &[], Some("/"), &[], Some(&svc));
        assert_eq!(owner.name, "com.opencodex.proxy");
        assert_eq!(owner.id, "launchd:com.opencodex.proxy");

        let worker = LaunchService {
            label: "org.example.worker".into(),
            arguments: vec!["/opt/homebrew/bin/node".into(), "/tmp/tasks/worker.mjs".into()],
        };
        let owner2 = resolve("node", None, None, &[], Some("/"), &[], Some(&worker));
        assert_eq!(owner2.name, "worker");
        assert_eq!(owner2.id, "launchd:org.example.worker");
    }

    #[test]
    fn ancestor_service_lookup_handles_cycles() {
        let mut commands = HashMap::new();
        commands.insert(100, ProcessCommand { parent_pid: 1, title: "/bin/service".into() });
        commands.insert(101, ProcessCommand { parent_pid: 100, title: "node".into() });
        commands.insert(102, ProcessCommand { parent_pid: 103, title: "node".into() });
        commands.insert(103, ProcessCommand { parent_pid: 102, title: "node".into() });
        let mut services = HashMap::new();
        services.insert(
            100,
            LaunchService {
                label: "org.example.worker".into(),
                arguments: vec![],
            },
        );
        assert_eq!(
            find_ancestor_service(101, &commands, &services).map(|s| s.label.as_str()),
            Some("org.example.worker")
        );
        assert!(find_ancestor_service(102, &commands, &services).is_none());
    }

    #[test]
    fn python_module_and_script_target_parsing() {
        let owner = resolve(
            "Python",
            None,
            Some("/opt/homebrew/bin/python3"),
            &["python3", "-u", "-m", "http.server"],
            Some("/"),
            &[],
            None,
        );
        assert_eq!(owner.name, "http.server");
        assert_eq!(owner.id, "module:http.server");

        let t = script_target(
            &[
                "node".into(),
                "--require".into(),
                "/tmp/preload.js".into(),
                "src/my server.mjs".into(),
                "--port".into(),
                "4000".into(),
            ],
            Some("/tmp/my project"),
        );
        assert_eq!(t.path.as_deref(), Some("/tmp/my project/src/my server.mjs"));
        assert_eq!(t.module, None);

        assert_eq!(
            script_target(&["node".into(), "-e".into(), "SECRET=anything.js".into()], Some("/")).path,
            None
        );
        assert_eq!(
            script_target(&["node".into(), "--eval=anything.js".into()], Some("/")).path,
            None
        );
    }

    #[test]
    fn package_json_and_nested_git_isolation() {
        let base = std::env::temp_dir().join(format!("port-menu-pkg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let nested = base.join("independent-project");
        fs::create_dir_all(nested.join(".git")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(base.join("package.json"), r#"{"name":"@example/api"}"#).unwrap();

        let owner = resolve(
            "node",
            None,
            Some("/opt/homebrew/bin/node"),
            &["node", base.join("src/server.js").to_str().unwrap()],
            Some("/"),
            &[],
            None,
        );
        assert_eq!(owner.name, "@example/api");

        let nested_owner = resolve(
            "node",
            None,
            Some("/opt/homebrew/bin/node"),
            &["node"],
            nested.to_str(),
            &[],
            None,
        );
        assert_eq!(nested_owner.name, "independent-project");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fallback_filter_cases() {
        assert!(should_keep_fallback_process("beam.smp", Some("/Users/me/work/api")));
        assert!(should_keep_fallback_process("python3.12", Some("/Users/me/work/api")));
        assert!(should_keep_fallback_process("com.docke", Some("/")));
        assert!(should_keep_fallback_process("docker-proxy", Some("/")));
        assert!(should_keep_fallback_process("vpnkit-bridge", Some("/")));
        assert!(!should_keep_fallback_process("Spotify", Some("/Applications/Spotify.app/Contents/MacOS")));
        assert!(!should_keep_fallback_process("Figma", Some("/Applications/Figma.app/Contents/MacOS")));
    }

    #[test]
    fn docker_and_meaningful_dirs() {
        assert_eq!(resolve("com.docke", None, None, &[], Some("/"), &[], None).name, "Docker");
        assert_eq!(
            resolve("beam.smp", None, None, &[], Some("/tmp/api-backend"), &[], None).name,
            "api-backend"
        );
        assert_eq!(
            resolve("beam.smp", None, None, &[], Some("/tmp/api-backend/_build"), &[], None).name,
            "beam.smp"
        );
    }
}
