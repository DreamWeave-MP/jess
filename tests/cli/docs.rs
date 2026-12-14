//! Executable documentation examples that need a loopback service, and the guide `jess docs`
//! carries.

use std::path::Path;

use super::common::{http::Server, jess};

/// Every Markdown page under `folder`, by its path below `root` without the extension, with
/// forward slashes.
fn guide_pages(folder: &Path, root: &Path, found: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            guide_pages(&path, root, found);
        } else if path.extension().is_some_and(|kind| kind == "md") {
            let name: Vec<String> = path
                .strip_prefix(root)
                .unwrap()
                .with_extension("")
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            found.push((name.join("/"), std::fs::read_to_string(&path).unwrap()));
        }
    }
}

/// The program carries a checked-in list of the guide's pages, so a page added to the site and
/// not to `src/cli/guide.rs` fails here: `jess docs` lists every page on disk except the ones the
/// site generates from the source documentation, under the names it takes.
#[test]
fn jess_docs_lists_every_page_of_the_guide() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("site/content/docs");
    let mut pages = Vec::new();
    guide_pages(&root, &root, &mut pages);
    let mut expected: Vec<String> = pages
        .into_iter()
        .filter(|(_, source)| !source.contains("<!-- Generated from the API documentation in Jess source. -->"))
        .map(|(name, _)| match name.as_str() {
            "_index" => "index".to_owned(),
            name => name.trim_end_matches("/_index").to_owned(),
        })
        .collect();
    expected.sort();
    let output = jess().arg("docs").output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut listed: Vec<&str> = stdout
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with(' ') && !line.starts_with("The "))
        .collect();
    listed.sort_unstable();
    assert_eq!(listed, expected);
}

#[test]
fn the_http_tutorial_fetches_a_loopback_resource() {
    let server = Server::start();
    server.serve("/message", "text/plain", "hello from the fixture");
    let output = jess()
        .args([
            "run",
            "--capability",
            "network.dns.resolve",
            "--capability",
            "network.tcp.connect",
            "tests/fixtures/docs/http-get.jsl",
            &server.url("/message"),
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "hello from the fixture\n");
    assert_eq!(server.requests(), ["/message"]);
}
