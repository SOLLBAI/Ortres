use std::path::{Path, PathBuf};

use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::super::server_arguments;
use super::super::tests::invocation;
use super::*;
use crate::server_ownership::hold_server_ownership_lock;

fn user_with_an_old_home() -> TempDir {
    let user = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(user.path().join(".t3/userdata")).unwrap();
    user
}

fn host(user: &Path, variables: &[(&str, &str)]) -> Host {
    let variables = variables.iter();
    let variables = variables.map(|(name, value)| ((*name).to_owned(), Some((*value).to_owned())));
    let home_directory = user.to_str().unwrap().to_owned();
    Host::new(variables.collect(), home_directory, user.to_owned())
}

async fn chosen(args: &[&str], host: &Host) -> Result<Option<PathBuf>, Failure> {
    let home = choose(&invocation(args), host).await?;
    Ok(home.map(|home| home.base_dir))
}

/// The words of a command and the variables beside it.
type Started<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);

#[tokio::test]
async fn moves_the_old_home_only_where_no_other_is_named() {
    let elsewhere: [Started; 7] = [
        (&["serve", "--base-dir", "other"], &[]),
        (&["serve"], &[("ORTRES_HOME", "other")]),
        (&["serve"], &[("T3CODE_HOME", "other")]),
        (&["start", "--bootstrap-fd", "3"], &[]),
        (&["start"], &[("ORTRES_BOOTSTRAP_FD", "3")]),
        (
            &["start"],
            &[("VITE_DEV_SERVER_URL", "http://127.0.0.1:5173")],
        ),
        (&["start", "--dev-url", "http://127.0.0.1:5173"], &[]),
    ];
    for (args, variables) in elsewhere {
        let user = user_with_an_old_home();
        let found = chosen(args, &host(user.path(), variables)).await;
        assert_eq!(found, Ok(None), "{args:?} {variables:?}");
        assert!(!user.path().join(".ortres").exists(), "{args:?}");
    }
    for args in [&["serve"][..], &["start"], &["--port=80"]] {
        let user = user_with_an_old_home();
        let found = chosen(args, &host(user.path(), &[("ORTRES_HOME", " ")])).await;
        assert_eq!(found, Ok(Some(user.path().join(".ortres"))), "{args:?}");
        assert!(user.path().join(".ortres/userdata").is_dir(), "{args:?}");
    }
}

#[tokio::test]
async fn a_setup_moves_the_old_home_by_the_same_rule() {
    for args in [&["service", "install"][..], &["up"]] {
        let user = user_with_an_old_home();
        let named = host(user.path(), &[("ORTRES_HOME", "other")]);
        let found = find(&invocation(args), &named).await.unwrap();
        assert_eq!(found.base_dir, user.path().join("other"), "{args:?}");
        assert!(!user.path().join(".ortres").exists(), "{args:?}");

        let host = host(user.path(), &[]);
        let state = user.path().join(".t3/userdata/server-runtime.json");
        let held = hold_server_ownership_lock(&state).unwrap();
        let found = find(&invocation(args), &host).await.unwrap();
        assert_eq!(found.base_dir, user.path().join(".t3"), "{args:?}");
        drop(held);
        let found = find(&invocation(args), &host).await.unwrap();
        assert_eq!(found.base_dir, user.path().join(".ortres"), "{args:?}");
    }
}

#[tokio::test]
async fn a_blank_folder_moves_nothing_and_hides_nothing() {
    let user = user_with_an_old_home();
    let host = host(user.path(), &[("ORTRES_HOME", "other")]);
    let blank = ["serve", "--base-dir="];
    assert!(chosen(&blank, &host).await.is_err());
    assert!(!user.path().join(".ortres").exists());
    std::fs::create_dir(user.path().join(".ortres")).unwrap();
    let found = chosen(&blank, &host).await;
    assert_eq!(found, Ok(Some(user.path().join(".ortres"))));
}

#[tokio::test]
async fn other_commands_follow_the_server_that_keeps_the_old_home() {
    let user = user_with_an_old_home();
    let host = host(user.path(), &[]);
    let refused = Home::find(&host, None).err();
    let Some(Failure(refused)) = refused else {
        panic!("it was found");
    };
    assert!(refused.contains("was not moved"), "{refused}");
    let state = user.path().join(".t3/userdata/server-runtime.json");
    let held = hold_server_ownership_lock(&state).unwrap();
    let found = Home::find(&host, None).unwrap();
    assert_eq!(found.base_dir, user.path().join(".t3"));
    drop(held);
    assert!(Home::find(&host, None).is_err());
}

#[test]
fn tells_the_server_its_home_once() {
    let host = Host::new(Vec::new(), "/home/user".to_owned(), "/".into());
    let home = Home::at(Path::new("/home/user/.ortres"));
    let blank = invocation(&["serve", "--base-dir=", "./app"]);
    let args = tell(server_arguments(&blank, &host), Some(&home));
    let expected = [
        "--without-node",
        "--base-dir=/home/user/.ortres",
        "--headless=true",
        "--auto-bootstrap-project-from-cwd=false",
        "--no-browser=true",
        "--",
        "./app",
    ];
    assert_eq!(args, expected);
    let named = server_arguments(&invocation(&["serve", "--base-dir=other"]), &host);
    assert_eq!(tell(named.clone(), None), named);
}
