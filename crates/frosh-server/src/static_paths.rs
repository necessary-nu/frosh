//! No spelling of a path gets a static file past a middleware that compares it.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use poem::Error;
use poem::endpoint::BoxEndpoint;
use poem::http::StatusCode;
use poem::test::TestClient;

use crate::assets::StaticFilesMiddleware;
use crate::{App, EmbeddedAssets, static_files, static_files_embedded};

/// A directory of files that each hold their own path.
struct StaticRoot {
    dir: PathBuf,
    files: Vec<&'static str>,
}

impl StaticRoot {
    fn new(files: &[&'static str]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("frosh-paths-{}-{id}", std::process::id()));
        for file in files {
            let path = dir.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, file).unwrap();
        }
        Self {
            dir,
            files: files.to_vec(),
        }
    }

    fn on_disk(&self) -> StaticFilesMiddleware {
        static_files(&self.dir)
    }

    fn embedded(&self) -> StaticFilesMiddleware {
        let assets = EmbeddedAssets::default();
        static_files_embedded(
            self.files
                .iter()
                .fold(assets, |assets, file| assets.insert(*file, file.as_bytes())),
        )
    }
}

impl Drop for StaticRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn get(client: &TestClient<BoxEndpoint<'static>>, path: &str) -> (u16, String) {
    let response = client.get(path).send().await.0;
    let status = response.status().as_u16();
    (status, response.into_body().into_string().await.unwrap())
}

// [spec:frosh:req:assets.one-path/test]
#[tokio::test]
async fn no_spelling_serves_a_guarded_file() -> Result<(), String> {
    const SPELLINGS: [&str; 39] = [
        "/private/key.txt",
        "/private%2Fkey.txt",
        "/private%2fkey.txt",
        "/%70rivate/key.txt",
        "/%70rivate%2Fkey.txt",
        "//private/key.txt",
        "/private//key.txt",
        "/./private/key.txt",
        "/%2E/private/key.txt",
        "/private/./key.txt",
        "/%2e%2Fprivate/key.txt",
        "/public/../private/key.txt",
        "/public/%2E%2E/private/key.txt",
        "/public%2F..%2Fprivate%2Fkey.txt",
        "/private\\key.txt",
        "/private%5Ckey.txt",
        "/private%5ckey.txt",
        "/public\\..\\private\\key.txt",
        "/%2Fprivate/key.txt",
        "/%5Cprivate/key.txt",
        "/private%252Fkey.txt",
        "/%2570rivate/key.txt",
        "/private%2F%2Fkey.txt",
        "/private%2F",
        "/private%2Findex.html",
        "/private%2F%40dir/key.txt",
        "/private/key.txt/",
        "/private%2Fkey.txt/",
        "/@me/key.txt",
        "/%40me/key.txt",
        "/%40me%2Fkey.txt",
        "/exact.txt",
        "/exact.txt/",
        "/exact.txt%2F",
        "/exact.txt/.",
        "/exact%2Etxt",
        "/%65xact.txt/",
        "/PRIVATE/key.txt",
        "/EXACT.TXT",
    ];

    struct Report {
        served: Vec<String>,
        public: Vec<(u16, String)>,
    }

    /// Refuses `private/`, `@me/` and `exact.txt` below `prefix`.
    fn guarded(app: App<()>, prefix: &'static str) -> App<()> {
        app.use_middleware(move |ctx| async move {
            let below = ctx.url().path().strip_prefix(prefix).unwrap_or_default();
            if ["/private/", "/@me/"]
                .iter()
                .any(|dir| below.starts_with(dir))
                || below == "/exact.txt"
            {
                return Err(Error::from_status(StatusCode::UNAUTHORIZED));
            }
            ctx.next().await
        })
    }

    async fn produce() -> Report {
        let root = StaticRoot::new(&[
            "private/key.txt",
            "private/@dir/key.txt",
            "private/index.html",
            "@me/key.txt",
            "exact.txt",
            "public/a.txt",
        ]);
        let mut report = Report {
            served: Vec::new(),
            public: Vec::new(),
        };
        for files in [StaticRoot::on_disk, StaticRoot::embedded] {
            let mounted = App::<()>::new().with(files(&root));
            let below_a_base_path = App::new().base_path("/base");
            for (prefix, app) in [
                ("", guarded(App::new(), "").with(files(&root))),
                (
                    "/base",
                    guarded(below_a_base_path, "/base").with(files(&root)),
                ),
                (
                    "/assets",
                    guarded(App::new(), "/assets").mount_app("/assets", mounted),
                ),
            ] {
                let client = app.test_client();
                for spelling in SPELLINGS {
                    let path = format!("{prefix}{spelling}");
                    let (status, body) = get(&client, &path).await;
                    if ![401, 404].contains(&status) {
                        report.served.push(format!("{path}: {status} {body}"));
                    }
                }
                let public = format!("{prefix}/public/a.txt");
                report.public.push(get(&client, &public).await);
            }
        }
        report
    }

    fn assert_report(Report { served, public }: Report) -> Result<(), String> {
        if !served.is_empty() {
            return Err(format!("served past the middleware: {served:#?}"));
        }
        if public != vec![(200, "public/a.txt".to_owned()); 6] {
            return Err(format!("a public file was not served: {public:?}"));
        }
        Ok(())
    }

    assert_report(produce().await)
}

// [spec:frosh:req:assets.one-path/test]
#[cfg(unix)] // Windows allows few of these names.
#[tokio::test]
async fn names_that_need_escapes_have_one_path() -> Result<(), String> {
    const PATHS: [(&str, &str); 15] = [
        ("/caps/INDEX.HTML", "caps/INDEX.HTML"),
        ("/a%20b.txt", "a b.txt"),
        ("/s%C3%B8k/%E6%97%A5.txt", "søk/日.txt"),
        ("/s%c3%b8k/%e6%97%a5.txt", "søk/日.txt"),
        ("/søk/日.txt", "søk/日.txt"),
        ("/100%25.txt", "100%.txt"),
        ("/100%.txt", "100%.txt"),
        ("/a%2520b.txt", "a%20b.txt"),
        ("/a%252Fb.txt", "a%2Fb.txt"),
        ("/%25FF.txt", "%FF.txt"),
        ("/logo@2x.txt", "logo@2x.txt"),
        ("/~me+you's,(1);=&$!*.txt", "~me+you's,(1);=&$!*.txt"),
        ("/%5Bid%5D%7C%22.txt", "[id]|\".txt"),
        ("/[id]|%22.txt", "[id]|\".txt"),
        ("/%23%3F.txt", "#?.txt"),
    ];
    const OTHER_PATHS: [&str; 8] = [
        "/caps",
        "/caps/index.html",
        "/logo%402x.txt",
        "/~me%2Byou's,(1);=&$!*.txt",
        "/%FF.txt",
        "/a+b.txt",
        "/a%2520b.txt/",
        "/s%F8k/%E6%97%A5.txt",
    ];

    struct Report {
        named: Vec<(&'static str, &'static str, (u16, String))>,
        misnamed: Vec<(&'static str, u16)>,
    }

    async fn produce() -> Report {
        let files: Vec<_> = PATHS.iter().map(|(_, file)| *file).collect();
        let root = StaticRoot::new(&files);
        let mut report = Report {
            named: Vec::new(),
            misnamed: Vec::new(),
        };
        for files in [root.on_disk(), root.embedded()] {
            let client = App::<()>::new().with(files).test_client();
            for (path, file) in PATHS {
                report.named.push((path, file, get(&client, path).await));
            }
            for path in OTHER_PATHS {
                report.misnamed.push((path, get(&client, path).await.0));
            }
        }
        report
    }

    fn assert_report(Report { named, misnamed }: Report) -> Result<(), String> {
        for (path, file, (status, body)) in named {
            if status != 200 || body != file {
                return Err(format!("{path} must serve {file:?}: {status} {body:?}"));
            }
        }
        match misnamed.iter().find(|(_, status)| *status != 404) {
            Some(second_path) => Err(format!("a file has another path: {second_path:?}")),
            None => Ok(()),
        }
    }

    assert_report(produce().await)
}

// [spec:frosh:req:assets.one-path/test]
#[cfg(unix)]
#[tokio::test]
async fn links_are_served_under_their_own_name() -> Result<(), String> {
    struct Report {
        linked: Vec<(u16, String)>,
        respelled: Vec<u16>,
    }

    async fn produce() -> Report {
        let root = StaticRoot::new(&["releases/v2/app.txt"]);
        let link = |target: &str, name: &str| {
            std::os::unix::fs::symlink(root.dir.join(target), root.dir.join(name)).unwrap();
        };
        link("releases/v2", "current");
        link("releases/v2/app.txt", "latest.txt");
        let client = App::<()>::new().with(root.on_disk()).test_client();
        let mut report = Report {
            linked: Vec::new(),
            respelled: Vec::new(),
        };
        for path in ["/current/app.txt", "/latest.txt"] {
            report.linked.push(get(&client, path).await);
        }
        for path in ["/CURRENT/app.txt", "/current/APP.txt", "/Latest.txt"] {
            report.respelled.push(get(&client, path).await.0);
        }
        report
    }

    fn assert_report(Report { linked, respelled }: Report) -> Result<(), String> {
        if linked != vec![(200, "releases/v2/app.txt".to_owned()); 2] {
            return Err(format!("a link inside the root broke: {linked:?}"));
        }
        if respelled != [404; 3] {
            return Err(format!("a link has another path: {respelled:?}"));
        }
        Ok(())
    }

    assert_report(produce().await)
}
