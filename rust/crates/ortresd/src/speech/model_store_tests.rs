//! `SpeechModelStore.test.ts`, with a server of its own in place of the download host.

use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use super::*;

const SPLIT: usize = 20;

pub(crate) fn sound_of_a_model() -> Vec<u8> {
    (0..64_u32).map(|index| (index * 7) as u8).collect()
}

pub(crate) fn file_of(name: &str, bytes: &[u8]) -> ModelFile {
    ModelFile {
        id: format!("fixture/{name}"),
        revision: "a".repeat(40),
        filename: format!("{name}.gguf"),
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(bytes)),
    }
}

/// How a download host answers.
#[derive(Clone)]
pub(crate) enum Served {
    Whole(Vec<u8>),
    /// Breaks off once, and serves the rest when it is asked for it.
    InTwo(Vec<u8>),
    /// Sends a part and nothing more, but stays connected.
    Stalled(Vec<u8>),
}

/// The path and the range of a request.
type Asked = (String, Option<String>);

pub(crate) struct Host {
    pub url: String,
    pub asked: Arc<Mutex<Vec<Asked>>>,
    pub was_asked: Arc<Notify>,
}

pub(crate) async fn host(served: Served) -> Host {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = Host {
        url: format!("http://{}", listener.local_addr().unwrap()),
        asked: Arc::default(),
        was_asked: Arc::default(),
    };
    let (asked, was_asked) = (Arc::clone(&host.asked), Arc::clone(&host.was_asked));
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (asked, was_asked) = (Arc::clone(&asked), Arc::clone(&was_asked));
            let served = served.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.unwrap());
                }
                let head = String::from_utf8(head).unwrap();
                let path = head.split(' ').nth(1).unwrap().to_owned();
                let range = head.lines().find_map(|line| {
                    let (name, value) = line.split_once(": ")?;
                    (name.eq_ignore_ascii_case("range")).then(|| value.to_owned())
                });
                asked.lock().unwrap().push((path, range.clone()));
                let (status, bytes, sent) = match &served {
                    Served::Whole(bytes) => ("200 OK", &bytes[..], bytes.len()),
                    Served::InTwo(bytes) if range.is_some() => {
                        ("206 Partial Content", &bytes[SPLIT..], bytes.len() - SPLIT)
                    }
                    Served::InTwo(bytes) | Served::Stalled(bytes) => ("200 OK", &bytes[..], SPLIT),
                };
                let mut head = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n", bytes.len());
                if range.is_some() {
                    let whole = SPLIT + bytes.len();
                    head += &format!("content-range: bytes {SPLIT}-{}/{whole}\r\n", whole - 1);
                }
                head += "connection: close\r\n\r\n";
                socket.write_all(head.as_bytes()).await.unwrap();
                socket.write_all(&bytes[..sent]).await.unwrap();
                socket.flush().await.unwrap();
                was_asked.notify_one();
                if matches!(served, Served::Stalled(_)) {
                    std::future::pending::<()>().await;
                }
            });
        }
    });
    host
}

struct Harness {
    folder: TempDir,
    store: Arc<ModelStore>,
    model: ModelFile,
    host: Host,
}

impl Harness {
    /// A file of the right size and with other bytes is already there.
    async fn new(served: Served) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let models = folder.path().join("speech/models");
        fs::create_dir_all(&models).unwrap();
        fs::write(models.join("model.gguf"), [0; 64]).unwrap();
        let host = host(served).await;
        let home = folder.path().join("home").to_string_lossy().into_owned();
        Self {
            store: Arc::new(ModelStore::with_host(folder.path(), home, host.url.clone())),
            folder,
            model: file_of("model", &sound_of_a_model()),
            host,
        }
    }

    fn installed(&self) -> PathBuf {
        self.store.path(&self.model)
    }

    fn files(&self) -> Vec<String> {
        let files = fs::read_dir(&self.store.directory).unwrap();
        let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<String> = names.collect();
        names.sort();
        names
    }

    async fn download(&self) -> Result<PathBuf, String> {
        self.store.download(&self.model, &Arc::default()).await
    }
}

#[tokio::test]
async fn resumes_an_interrupted_transfer_and_replaces_a_corrupt_file() {
    let h = Harness::new(Served::InTwo(sound_of_a_model())).await;
    assert!(h.store.is_ready(&h.model));
    assert_eq!(h.store.installed_path(&h.model).await, None);
    assert!(!h.store.is_ready(&h.model));

    let progress = Arc::<Progress>::default();
    let installed = h.store.download(&h.model, &progress).await;
    assert_eq!(installed, Ok(h.installed()));
    assert_eq!(progress.downloaded.load(Ordering::Relaxed), 64);
    let path = format!("/fixture/model/resolve/{}/model.gguf", "a".repeat(40));
    let expected = [
        (path.clone(), None),
        (path, Some(format!("bytes={SPLIT}-"))),
    ];
    assert_eq!(*h.host.asked.lock().unwrap(), expected);
    assert_eq!(fs::read(h.installed()).unwrap(), sound_of_a_model());
    assert_eq!(h.files(), ["model.gguf", "model.gguf.verified"]);
    assert!(h.store.is_ready(&h.model));
    let installed = h.store.installed_path(&h.model).await;
    assert_eq!(installed, Some(h.installed()));
    assert_eq!(h.download().await, Ok(h.installed()));
    assert_eq!(h.host.asked.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn refuses_and_removes_a_download_with_another_checksum() {
    let h = Harness::new(Served::Whole(vec![1; 64])).await;
    let error = "Speech model download failed: verification.";
    assert_eq!(h.download().await, Err(error.to_owned()));
    assert_eq!(h.files(), ["model.gguf"]);
    assert_eq!(h.store.installed_path(&h.model).await, None);

    let h = Harness::new(Served::Whole(vec![1; 65])).await;
    let error = "Speech model download failed: size.";
    assert_eq!(h.download().await, Err(error.to_owned()));
    assert_eq!(h.files(), ["model.gguf"]);
    assert_eq!(h.host.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn removes_only_what_a_download_left() {
    let h = Harness::new(Served::Stalled(sound_of_a_model())).await;
    tokio::select! {
        _ = h.download() => panic!("the host never sent all"),
        () = h.host.was_asked.notified() => {}
    }
    assert_eq!(h.files(), ["model.gguf"]);
    assert_eq!(fs::read(h.installed()).unwrap(), [0; 64]);

    let left = "model.gguf.f660de6c-e172-4146-8ffe-d3c32eb48cd4.part";
    fs::write(h.store.directory.join(left), "part").unwrap();
    let notes = h.store.directory.join("model.gguf.notes.part");
    fs::write(notes, "not a download").unwrap();
    ModelStore::open(h.folder.path(), String::new());
    assert_eq!(h.files(), ["model.gguf", "model.gguf.notes.part"]);
}

#[tokio::test]
async fn links_a_file_from_another_folder_and_never_removes_it() {
    let h = Harness::new(Served::Whole(Vec::new())).await;
    let elsewhere = h.folder.path().join("elsewhere");
    let nested = elsewhere.join("hub/snapshots");
    fs::create_dir_all(&nested).unwrap();
    let impostor = elsewhere.join("same-size.gguf");
    let existing = nested.join("renamed-by-the-other-app.gguf");
    fs::write(&impostor, [0; 64]).unwrap();
    fs::write(&existing, sound_of_a_model()).unwrap();
    let link = |source: &Path| {
        let source = source.to_string_lossy().into_owned();
        h.store.link(vec![h.model.clone()], source)
    };

    assert_eq!(link(&impostor).await, Ok(Vec::new()));
    assert_eq!(h.store.linked_from(&h.model), None);

    assert_eq!(link(&elsewhere).await, Ok(vec![h.model.id.clone()]));
    let source = h.store.linked_from(&h.model).unwrap();
    assert_eq!(Path::new(&source), existing);
    let installed = h.store.installed_path(&h.model).await;
    assert_eq!(installed, Some(h.installed()));
    assert_eq!(link(&h.store.directory).await, Ok(Vec::new()));
    let installed = h.store.installed_path(&h.model).await;
    assert_eq!(installed, Some(h.installed()));

    h.store.remove(&h.model).unwrap();
    assert!(!h.store.is_ready(&h.model));
    assert_eq!(fs::read(&existing).unwrap(), sound_of_a_model());
    assert!(h.host.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn uses_the_copy_of_the_hugging_face_cache() {
    let h = Harness::new(Served::Whole(Vec::new())).await;
    let cached = h.store.known_copies(&h.model).remove(0);
    let folder = format!("models--fixture--model/snapshots/{}", "a".repeat(40));
    assert!(cached.ends_with(Path::new(&folder).join("model.gguf")));
    fs::create_dir_all(cached.parent().unwrap()).unwrap();
    fs::write(&cached, sound_of_a_model()).unwrap();

    assert_eq!(h.download().await, Ok(h.installed()));
    let source = h.store.linked_from(&h.model).unwrap();
    assert_eq!(Path::new(&source), cached);
    assert!(h.host.asked.lock().unwrap().is_empty());
}
