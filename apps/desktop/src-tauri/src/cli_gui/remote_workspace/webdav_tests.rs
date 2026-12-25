use super::*;
use std::{fs, path::PathBuf};
use uuid::Uuid;

fn project() -> PathBuf {
    let path = std::env::temp_dir().join(format!("remoteai-dav-{}", Uuid::new_v4()));
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn authenticated_dav_reads_and_atomically_writes_only_the_selected_project() {
    let root = project();
    let outside = root.with_extension("outside");
    fs::write(&outside, "outside sentinel").unwrap();
    let bridge = WebDavBridge::start(&root).unwrap();
    let base = format!("http://{}/m0/", bridge.address());
    let client = reqwest::blocking::Client::new();

    let unauthorized = client
        .request(reqwest::Method::OPTIONS, &base)
        .send()
        .unwrap();
    assert_eq!(unauthorized.status(), reqwest::StatusCode::UNAUTHORIZED);

    let options = client
        .request(reqwest::Method::OPTIONS, &base)
        .basic_auth("remoteai", Some(bridge.password()))
        .send()
        .unwrap();
    assert_eq!(options.status(), reqwest::StatusCode::OK);
    assert_eq!(options.headers().get("dav").unwrap(), "1, 2");

    let put = client
        .put(format!("{base}hello.txt"))
        .basic_auth("remoteai", Some(bridge.password()))
        .body("local project write")
        .send()
        .unwrap();
    assert_eq!(put.status(), reqwest::StatusCode::CREATED);
    let read = client
        .get(format!("{base}hello.txt"))
        .basic_auth("remoteai", Some(bridge.password()))
        .send()
        .unwrap();
    assert_eq!(read.text().unwrap(), "local project write");
    assert_eq!(
        fs::read_to_string(root.join("hello.txt")).unwrap(),
        "local project write"
    );

    let listing = client
        .request(reqwest::Method::from_bytes(b"PROPFIND").unwrap(), &base)
        .basic_auth("remoteai", Some(bridge.password()))
        .header("Depth", "1")
        .send()
        .unwrap();
    assert_eq!(listing.status().as_u16(), 207);
    assert!(listing.text().unwrap().contains("hello.txt"));

    let traversal = client
        .put(format!("{base}%2e%2e/outside"))
        .basic_auth("remoteai", Some(bridge.password()))
        .body("must not escape")
        .send()
        .unwrap();
    assert_eq!(traversal.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "outside sentinel");

    drop(bridge);
    let _ = fs::remove_file(outside);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn dav_does_not_follow_project_symlinks() {
    use std::os::unix::fs::symlink;
    let root = project();
    let outside = root.with_extension("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret"), "outside").unwrap();
    symlink(&outside, root.join("linked")).unwrap();
    let bridge = WebDavBridge::start(&root).unwrap();
    let client = reqwest::blocking::Client::new();
    let read = client
        .get(format!("http://{}/m0/linked/secret", bridge.address()))
        .basic_auth("remoteai", Some(bridge.password()))
        .send()
        .unwrap();
    assert_eq!(read.status(), reqwest::StatusCode::FORBIDDEN);
    drop(bridge);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(outside).unwrap();
}
