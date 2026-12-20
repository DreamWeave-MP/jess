use super::*;

#[test]
fn a_page_reads_in_a_terminal() {
    let source = "---\ntitle: 'A page''s title'\ndescription: Plain words.\nweight: 1\n---\n\nSee [the guide](@/docs/scripting/applications.md#windows), \
                  [packages](@/docs/scripting/_index.md), [`jess.gpu`](@/docs/api/gpu.md#windows), and [the rules](@/governance.md).\n\n\
                  {{ api_signature(value=\"jess run <SCRIPT>\") }}\n\n{% usage_note(title=\"Take care\") %}\nWith this.\n{% end %}\n\n\
                  ```luau\nlocal nested = {{ 1 }}\n-- [a link](@/docs/cli/run.md) in code\n```\n";
    assert_eq!(field(source, "title").as_deref(), Some("A page's title"));
    assert_eq!(field(source, "description").as_deref(), Some("Plain words."));
    assert_eq!(
        plain(body(source)),
        "See [the guide] (jess docs scripting/applications), [packages] (jess docs scripting), [`jess.gpu`] (API \
         reference: in the types jess luau-types writes), and [the rules] (on the site).\n\n`jess run <SCRIPT>`\n\n\
         **Take care**\nWith this.\n\n\n```luau\nlocal nested = {{ 1 }}\n-- [a link](@/docs/cli/run.md) in code\n```\n"
    );
}

/// Every page a page of the guide sends its reader to with `jess docs` is one it carries, and
/// nothing only the site's generator reads is left in prose.
#[test]
fn every_page_the_guide_points_at_is_carried() {
    let names: Vec<&str> = pages().map(|(name, _)| name).collect();
    for expected in [
        "index",
        "scripting/applications",
        "cookbook/window",
        "reference/manifest",
        "api",
    ] {
        assert!(names.contains(&expected), "{expected} is missing from {names:?}");
    }
    assert!(!names.contains(&"api/gpu"), "the generated reference lives in the types");
    assert!(names.iter().all(|name| !name.contains('\\')), "{names:?}");
    for (name, source) in pages() {
        assert!(
            field(source, "title").is_some_and(|title| !title.is_empty()),
            "{name} has no title"
        );
        let text = plain(body(source));
        for pointed in text.split("(jess docs ").skip(1) {
            let page = pointed.split(')').next().unwrap_or_default();
            assert!(names.contains(&page), "{name} points at {page}, which isn't carried");
        }
        let prose: String = text.split("```").step_by(2).collect();
        assert!(
            !prose.contains(LINK) && !prose.contains("{% "),
            "{name} keeps site syntax in prose"
        );
    }
}
