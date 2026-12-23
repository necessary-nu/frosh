use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const PUBLIC_GIT: &str = "https://github.com/necessary-nu/frosh";

/// A commit that others can fetch, and where from.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PublishedRevision {
    git: String,
    rev: String,
}

/// Tells Cargo to compile `published_revision` in as `FROSH_SOURCE`.
// [spec:frosh:req:cli.init-pinned-source]
pub fn directives(checkout: &Path) -> String {
    let mut directives = String::new();
    for input in revision_inputs(checkout) {
        directives.push_str(&format!("cargo::rerun-if-changed={}\n", input.display()));
    }
    if let Some(PublishedRevision { git, rev }) = published_revision(checkout) {
        directives.push_str(&format!("cargo::rustc-env=FROSH_SOURCE={git}#{rev}\n"));
    }
    directives
}

/// The published commit whose code `checkout` holds, if it holds one: local
/// edits and commits that were never pushed cannot be fetched.
// [spec:frosh:req:cli.init-pinned-source]
fn published_revision(checkout: &Path) -> Option<PublishedRevision> {
    // Without this, Git would answer for a repository that encloses it.
    if !checkout.join(".git").exists() {
        return None;
    }
    if is_cargo_checkout(checkout) {
        installed_revision(checkout)
    } else {
        pushed_revision(checkout)
    }
}

/// Every existing file and directory `published_revision` depends on.
fn revision_inputs(checkout: &Path) -> Vec<PathBuf> {
    let mut inputs = vec![checkout.join("Cargo.toml")];
    if !is_cargo_checkout(checkout) {
        inputs.extend(["crates", "js"].map(|dir| checkout.join(dir)));
        inputs.extend(
            ["HEAD", "logs/HEAD", "packed-refs", "refs/remotes"]
                .iter()
                .filter_map(|path| git(checkout, &["rev-parse", "--git-path", path]))
                .map(|path| checkout.join(path)),
        );
    }
    // Cargo reruns a build script every time when one of its inputs is missing.
    inputs.retain(|path| path.exists());
    inputs
}

fn is_cargo_checkout(checkout: &Path) -> bool {
    checkout.join(".cargo-ok").is_file()
}

/// Reads the files themselves, because `cargo install --git` also works where
/// Git is not installed.
fn installed_revision(checkout: &Path) -> Option<PublishedRevision> {
    let git_dir = checkout.join(".git");
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let rev = match head.trim().strip_prefix("ref: ") {
        Some(branch) => fs::read_to_string(git_dir.join(branch)).ok()?,
        None => head,
    };
    // Cargo clones `git/checkouts/<repo>/<rev>` from `git/db/<repo>`, which
    // records the address it was fetched from.
    let repo = checkout.parent()?;
    let database = repo.parent()?.parent()?.join("db").join(repo.file_name()?);
    let fetched = fs::read_to_string(database.join("FETCH_HEAD")).ok()?;
    let source = fetched.lines().next()?.rsplit('\t').next()?;
    let url = source.rsplit_once(" of ").map_or(source, |(_, url)| url);
    Some(PublishedRevision {
        git: fetchable_url(url)?,
        rev: rev.trim().to_owned(),
    })
}

fn pushed_revision(checkout: &Path) -> Option<PublishedRevision> {
    let sources = ["status", "--porcelain", "--", "Cargo.toml", "crates", "js"];
    if !git(checkout, &sources)?.is_empty() {
        return None;
    }
    let remotes = git(checkout, &["remote"])?;
    let pushed = remotes
        .lines()
        .filter(|remote| {
            git(checkout, &["remote", "get-url", remote]).is_some_and(|url| is_public_git(&url))
        })
        .any(|remote| {
            let branches = format!("refs/remotes/{remote}");
            git(checkout, &["for-each-ref", "--contains", "HEAD", &branches])
                .is_some_and(|refs| !refs.is_empty())
        });
    if !pushed {
        return None;
    }
    Some(PublishedRevision {
        git: PUBLIC_GIT.to_owned(),
        rev: git(checkout, &["rev-parse", "HEAD"])?,
    })
}

fn git(checkout: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(args)
        // A Git hook that runs Cargo sets these to its own repository.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        // `git status` would otherwise lock the index to refresh it.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
}

fn is_public_git(url: &str) -> bool {
    let address = url.split_once("://").map_or(url, |(_, rest)| rest);
    let address = address.split_once('@').map_or(address, |(_, rest)| rest);
    let address = address.trim_end_matches('/').trim_end_matches(".git");
    PUBLIC_GIT.ends_with(&format!("://{}", address.replacen(':', "/", 1)))
}

/// Git records an SSH address without its user, so only the public repository
/// can be recognised from one.
fn fetchable_url(url: &str) -> Option<String> {
    if is_public_git(url) {
        return Some(PUBLIC_GIT.to_owned());
    }
    let (scheme, address) = url.split_once("://")?;
    match scheme {
        "file" => Some(url.to_owned()),
        "http" | "https" => {
            let (host, path) = address.split_once('/')?;
            let host = host.rsplit('@').next()?;
            Some(format!("{scheme}://{host}/{path}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{PublishedRevision, directives, git, published_revision};

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("frosh_source_{}_{label}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("crates")).unwrap();
        dir
    }

    fn run_git(checkout: &Path, args: &[&str]) -> String {
        git(checkout, args).unwrap_or_else(|| panic!("git {args:?} failed"))
    }

    fn commit(checkout: &Path, source: &str) -> String {
        fs::write(checkout.join("crates/lib.rs"), source).unwrap();
        run_git(checkout, &["add", "--all"]);
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let args = ["-c", "commit.gpgsign=false", "commit", "-qnm", "x"];
        run_git(checkout, &[&identity[..], &args[..]].concat());
        run_git(checkout, &["rev-parse", "HEAD"])
    }

    fn mark_pushed(checkout: &Path, remote: &str, url: &str) {
        run_git(checkout, &["remote", "add", remote, url]);
        let branch = format!("refs/remotes/{remote}/main");
        run_git(checkout, &["update-ref", &branch, "HEAD"]);
    }

    // [spec:frosh:req:cli.init-pinned-source/test]
    #[test]
    fn only_a_clean_pushed_checkout_is_published() -> Result<(), String> {
        struct Report {
            head: String,
            unpushed: Option<PublishedRevision>,
            pushed_to_a_fork: Option<PublishedRevision>,
            pushed: Option<PublishedRevision>,
            edited: Option<PublishedRevision>,
            enclosed: Option<PublishedRevision>,
        }

        fn produce() -> Report {
            let checkout = temp_dir("checkout");
            run_git(&checkout, &["init", "--quiet"]);
            let head = commit(&checkout, "// one\n");
            let unpushed = published_revision(&checkout);
            mark_pushed(&checkout, "fork", "https://github.com/someone/frosh.git");
            let pushed_to_a_fork = published_revision(&checkout);
            mark_pushed(&checkout, "origin", "git@github.com:necessary-nu/frosh.git");
            let pushed = published_revision(&checkout);
            fs::write(checkout.join("crates/lib.rs"), "// two\n").unwrap();
            let edited = published_revision(&checkout);
            let vendored = checkout.join("vendor/frosh");
            fs::create_dir_all(&vendored).unwrap();
            let enclosed = published_revision(&vendored);
            let _ = fs::remove_dir_all(&checkout);
            Report {
                head,
                unpushed,
                pushed_to_a_fork,
                pushed,
                edited,
                enclosed,
            }
        }

        fn assert_report(
            Report {
                head,
                unpushed,
                pushed_to_a_fork,
                pushed,
                edited,
                enclosed,
            }: Report,
        ) -> Result<(), String> {
            for (state, revision) in [
                ("unpushed", unpushed),
                ("pushed to a fork", pushed_to_a_fork),
                ("edited", edited),
                ("vendored", enclosed),
            ] {
                if let Some(revision) = revision {
                    return Err(format!("{state} code counts as published: {revision:?}"));
                }
            }
            let expected = PublishedRevision {
                git: "https://github.com/necessary-nu/frosh".to_owned(),
                rev: head,
            };
            if pushed.as_ref() != Some(&expected) {
                return Err(format!("expected {expected:?}, got {pushed:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init-pinned-source/test]
    #[test]
    fn an_installed_cli_names_its_repository() -> Result<(), String> {
        struct Report {
            found: Vec<Option<PublishedRevision>>,
        }

        fn produce() -> Report {
            let cargo = temp_dir("cargo-home").join("git");
            let checkout = cargo.join("checkouts/frosh-1a2b/abc1234");
            let database = cargo.join("db/frosh-1a2b");
            fs::create_dir_all(checkout.join(".git/refs/heads")).unwrap();
            fs::create_dir_all(&database).unwrap();
            fs::write(checkout.join(".cargo-ok"), "").unwrap();
            fs::write(checkout.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
            fs::write(checkout.join(".git/refs/heads/main"), "abc1234\n").unwrap();
            let mut found = vec![published_revision(&checkout)];
            for fetched in [
                "abc1234\t\tssh://github.com/necessary-nu/frosh\n",
                "abc1234\t\t'abc1234' of https://me:secret@example.com/me/frosh\n",
                "0\tnot-for-merge\tbranch 'x' of file:///srv/my frosh\n",
                "abc1234\t\tssh://example.com/me/frosh\n",
            ] {
                fs::write(database.join("FETCH_HEAD"), fetched).unwrap();
                found.push(published_revision(&checkout));
            }
            let _ = fs::remove_dir_all(cargo.parent().unwrap());
            Report { found }
        }

        fn assert_report(Report { found }: Report) -> Result<(), String> {
            let expected = [
                None,
                Some("https://github.com/necessary-nu/frosh"),
                Some("https://example.com/me/frosh"),
                Some("file:///srv/my frosh"),
                None,
            ]
            .map(|git| {
                git.map(|git| PublishedRevision {
                    git: git.to_owned(),
                    rev: "abc1234".to_owned(),
                })
            });
            if found != expected {
                return Err(format!("expected {expected:?}, got {found:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }

    // [spec:frosh:req:cli.init-pinned-source/test]
    #[test]
    fn directives_name_the_source_and_its_inputs() -> Result<(), String> {
        struct Report {
            checkout: PathBuf,
            head: String,
            unpushed: String,
            pushed: String,
        }

        fn produce() -> Report {
            let checkout = temp_dir("directives");
            run_git(&checkout, &["init", "--quiet"]);
            let head = commit(&checkout, "// one\n");
            let unpushed = directives(&checkout);
            mark_pushed(&checkout, "origin", "https://github.com/necessary-nu/frosh");
            let pushed = directives(&checkout);
            let _ = fs::remove_dir_all(&checkout);
            Report {
                checkout,
                head,
                unpushed,
                pushed,
            }
        }

        fn assert_report(
            Report {
                checkout,
                head,
                unpushed,
                pushed,
            }: Report,
        ) -> Result<(), String> {
            for input in ["crates", ".git/HEAD", ".git/refs/remotes"] {
                let path = checkout.join(input);
                let directive = format!("cargo::rerun-if-changed={}\n", path.display());
                if !pushed.contains(&directive) {
                    return Err(format!("a change to {input} goes unnoticed: {pushed}"));
                }
            }
            let source = format!("FROSH_SOURCE=https://github.com/necessary-nu/frosh#{head}\n");
            if unpushed.contains("FROSH_SOURCE") || !pushed.contains(&source) {
                return Err(format!("unpushed:\n{unpushed}\npushed:\n{pushed}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
