use std::sync::atomic::AtomicUsize;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;

use super::*;

const LOOSE: &str = "0123456789abcdef0123456789abcdef012345";

struct Stores {
    folder: tempfile::TempDir,
}

impl Stores {
    fn new() -> Self {
        let stores = Self {
            folder: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(stores.shared()).unwrap();
        std::fs::create_dir(stores.private()).unwrap();
        stores
    }

    fn private(&self) -> PathBuf {
        self.folder.path().join("private")
    }

    fn shared(&self) -> PathBuf {
        self.folder.path().join("shared")
    }

    fn write(&self, path: &str) {
        let path = self.private().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "object").unwrap();
    }

    async fn publish(&self, link: Link) -> Result<(), FileError> {
        publish_objects(&self.private(), &self.shared(), link).await
    }
}

fn hard_link() -> Link {
    Arc::new(|from, to| std::fs::hard_link(from, to))
}

/// Every file below `folder`, with `/` between the names.
fn files(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![(folder.to_owned(), String::new())];
    while let Some((folder, prefix)) = folders.pop() {
        for (name, is_directory) in read_directory(&folder).unwrap() {
            let name = format!("{prefix}{name}");
            match is_directory {
                true => folders.push((folder.join(&name[prefix.len()..]), format!("{name}/"))),
                false => found.push(name),
            }
        }
    }
    found.sort();
    found
}

#[tokio::test]
async fn publishes_only_objects_and_packs_with_an_index() {
    let stores = Stores::new();
    let pack = format!("pack/pack-{}", "a".repeat(40));
    let unindexed = format!("pack/pack-{}", "b".repeat(64));
    let loose = format!("0a/{LOOSE}");
    let sha256 = format!("ff/{}", "c".repeat(62));
    for path in [
        &loose,
        &sha256,
        &format!("{pack}.pack"),
        &format!("{pack}.idx"),
        &format!("{pack}.rev"),
        &format!("{pack}.mtimes"),
        &format!("{unindexed}.pack"),
        "0a/tmp_obj_1",
        "pack/tmp_pack_1",
        "lfs/tmp/1",
        "zz/file",
    ] {
        stores.write(path);
    }

    stores.publish(hard_link()).await.unwrap();

    let mut published = vec![
        loose,
        sha256,
        format!("{pack}.idx"),
        format!("{pack}.pack"),
        format!("{pack}.rev"),
    ];
    published.sort();
    assert_eq!(files(&stores.shared()), published);
}

#[tokio::test]
async fn links_the_metadata_of_a_pack_before_the_pack() {
    let stores = Stores::new();
    let base = format!("pack-{}", "a".repeat(40));
    for extension in [".pack", ".idx", ".rev", ".promisor", ".keep"] {
        stores.write(&format!("pack/{base}{extension}"));
    }
    let order = Arc::new(Mutex::new(Vec::new()));
    let link: Link = Arc::new({
        let order = order.clone();
        move |from, to| {
            let extension = from.extension().unwrap().to_str().unwrap().to_owned();
            order.lock().unwrap().push(extension);
            std::fs::hard_link(from, to)
        }
    });

    stores.publish(link).await.unwrap();

    let order = order.lock().unwrap().clone();
    assert_eq!(order, ["keep", "promisor", "rev", "idx", "pack"]);
}

#[tokio::test]
async fn leaves_an_object_that_is_already_there() {
    let stores = Stores::new();
    let object = format!("0a/{LOOSE}");
    stores.write(&object);
    std::fs::create_dir(stores.shared().join("0a")).unwrap();
    std::fs::write(stores.shared().join(&object), "of another writer").unwrap();

    let refused = |kind: io::ErrorKind| -> Link { Arc::new(move |_, _| Err(kind.into())) };
    for link in [
        hard_link(),
        refused(io::ErrorKind::PermissionDenied),
        refused(io::ErrorKind::Unsupported),
    ] {
        stores.publish(link).await.unwrap();
        let shared = std::fs::read_to_string(stores.shared().join(&object)).unwrap();
        assert_eq!(shared, "of another writer");
        assert!(stores.private().join(&object).exists());
    }
}

#[tokio::test]
async fn a_failure_stops_the_other_directories() {
    let stores = Stores::new();
    for directory in 0..64 {
        stores.write(&format!("{directory:02x}/{LOOSE}"));
    }
    let links = Arc::new(AtomicUsize::new(0));
    let link: Link = Arc::new({
        let links = links.clone();
        move |_, _| {
            links.fetch_add(1, Ordering::SeqCst);
            Err(io::ErrorKind::NotADirectory.into())
        }
    });

    let error = stores.publish(link).await.unwrap_err();

    let links = links.load(Ordering::SeqCst);
    assert!((1..=PUBLISH_CONCURRENCY).contains(&links), "{links} links");
    let error = error.storage_error("/repo", "publish");
    let message = error["cause"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.starts_with("BadResource: FileSystem.link ("),
        "{message}"
    );
    assert_eq!(error["_tag"], "VcsCheckpointStorageError");
    assert_eq!(error["operation"], CAPTURE_OPERATION);
    assert_eq!(error["cwd"], "/repo");
    assert_eq!(error["stage"], "publish");
}

#[tokio::test]
async fn a_drop_stops_after_the_objects_that_are_being_linked() {
    let stores = Stores::new();
    for directory in 0..64 {
        stores.write(&format!("{directory:02x}/{LOOSE}"));
    }
    let (reached, mut links) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let link: Link = Arc::new(move |from, to| {
        reached.send(()).unwrap();
        let _ = released.lock().unwrap().recv();
        std::fs::hard_link(from, to)
    });

    let private = stores.private();
    let work = stoppable(&private, {
        let publication = Publication {
            private_objects: stores.private(),
            shared_objects: stores.shared(),
            link,
        };
        // The links go on only once the drop has asked for the end.
        move |stop| {
            let seen = stop.clone();
            let deadline = Instant::now() + Duration::from_secs(20);
            let release = std::thread::spawn(move || {
                while !seen.is_set() && Instant::now() < deadline {
                    std::thread::yield_now();
                }
                drop(release);
            });
            let published = publication.run(stop);
            release.join().unwrap();
            published
        }
    });
    let mut work = Box::pin(work);
    tokio::select! {
        _ = &mut work => panic!("the links wait for the drop"),
        link = links.recv() => link.unwrap(),
    }
    drop(work);

    let published = files(&stores.shared()).len();
    assert!(
        (1..=PUBLISH_CONCURRENCY).contains(&published),
        "{published} links"
    );
}

#[tokio::test]
async fn a_large_file_storage_on_another_volume_gets_a_copy_and_no_partial_file() {
    let stores = Stores::new();
    let oid = "d".repeat(64);
    let object = format!("dd/dd/{oid}");
    stores.write(&object);
    stores.write("dd/dd/partial");
    stores.write("dd/notes");
    let objects = list_lfs_objects(&stores.private()).await.unwrap();
    assert_eq!(objects, [object.as_str()]);

    move_lfs_objects(objects, &stores.private(), stores.shared(), "id".to_owned())
        .await
        .unwrap();
    assert_eq!(files(&stores.shared()), [object.as_str()]);

    // The source is gone, so nothing could be moved or copied: the one that is there is enough.
    move_lfs_objects(
        vec![object.clone()],
        &stores.private(),
        stores.shared(),
        "id".to_owned(),
    )
    .await
    .unwrap();
    let missing = format!("ee/ee/{}", "e".repeat(64));
    let error = move_lfs_objects(
        vec![missing],
        &stores.private(),
        stores.shared(),
        "id".to_owned(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.tag(), "NotFound");
    assert_eq!(files(&stores.shared()), [object]);
}

#[tokio::test]
async fn no_large_file_storage_means_no_objects() {
    let stores = Stores::new();
    let source = stores.private().join("lfs/objects");
    assert_eq!(list_lfs_objects(&source).await.unwrap(), [""; 0]);
    stores.write("lfs/objects");
    assert_eq!(
        list_lfs_objects(&source).await.unwrap_err().tag(),
        "BadResource"
    );
}
