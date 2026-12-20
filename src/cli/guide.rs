//! The guide's pages, as `jess docs` carries them: every Markdown page under `site/content/docs`,
//! by its path without the extension, in order. A checked-in list rather than one a build script
//! writes, so editing a page rebuilds only the program, not the library. `tests/cli/docs.rs` fails
//! when a page on disk is missing here.

/// The guide's pages: each one's name, and its source.
pub const PAGES: &[(&str, &str)] = &[
    ("_index", include_str!("../../site/content/docs/_index.md")),
    ("api/_index", include_str!("../../site/content/docs/api/_index.md")),
    ("api/analysis", include_str!("../../site/content/docs/api/analysis.md")),
    ("api/application", include_str!("../../site/content/docs/api/application.md")),
    ("api/audio", include_str!("../../site/content/docs/api/audio.md")),
    ("api/backup", include_str!("../../site/content/docs/api/backup.md")),
    ("api/bench", include_str!("../../site/content/docs/api/bench.md")),
    ("api/context", include_str!("../../site/content/docs/api/context.md")),
    ("api/debug", include_str!("../../site/content/docs/api/debug.md")),
    ("api/events", include_str!("../../site/content/docs/api/events.md")),
    ("api/fs", include_str!("../../site/content/docs/api/fs.md")),
    ("api/gc", include_str!("../../site/content/docs/api/gc.md")),
    ("api/gpu", include_str!("../../site/content/docs/api/gpu.md")),
    ("api/http", include_str!("../../site/content/docs/api/http.md")),
    ("api/input", include_str!("../../site/content/docs/api/input.md")),
    ("api/interfaces", include_str!("../../site/content/docs/api/interfaces.md")),
    ("api/jess", include_str!("../../site/content/docs/api/jess.md")),
    ("api/jpk", include_str!("../../site/content/docs/api/jpk.md")),
    ("api/json", include_str!("../../site/content/docs/api/json.md")),
    ("api/l10n", include_str!("../../site/content/docs/api/l10n.md")),
    ("api/l3i", include_str!("../../site/content/docs/api/l3i.md")),
    ("api/log", include_str!("../../site/content/docs/api/log.md")),
    ("api/net", include_str!("../../site/content/docs/api/net.md")),
    ("api/package", include_str!("../../site/content/docs/api/package.md")),
    ("api/regex", include_str!("../../site/content/docs/api/regex.md")),
    ("api/render", include_str!("../../site/content/docs/api/render.md")),
    ("api/shader", include_str!("../../site/content/docs/api/shader.md")),
    ("api/sse", include_str!("../../site/content/docs/api/sse.md")),
    ("api/style", include_str!("../../site/content/docs/api/style.md")),
    ("api/symbols", include_str!("../../site/content/docs/api/symbols.md")),
    ("api/tensor", include_str!("../../site/content/docs/api/tensor.md")),
    ("api/test", include_str!("../../site/content/docs/api/test.md")),
    ("api/timer", include_str!("../../site/content/docs/api/timer.md")),
    ("api/toml", include_str!("../../site/content/docs/api/toml.md")),
    ("api/value", include_str!("../../site/content/docs/api/value.md")),
    ("api/websocket", include_str!("../../site/content/docs/api/websocket.md")),
    ("api/worker", include_str!("../../site/content/docs/api/worker.md")),
    ("api/yaml", include_str!("../../site/content/docs/api/yaml.md")),
    ("cli/_index", include_str!("../../site/content/docs/cli/_index.md")),
    ("cli/check", include_str!("../../site/content/docs/cli/check.md")),
    (
        "cli/global-options",
        include_str!("../../site/content/docs/cli/global-options.md"),
    ),
    ("cli/install", include_str!("../../site/content/docs/cli/install.md")),
    ("cli/package", include_str!("../../site/content/docs/cli/package.md")),
    ("cli/run", include_str!("../../site/content/docs/cli/run.md")),
    ("cli/test", include_str!("../../site/content/docs/cli/test.md")),
    (
        "cli/utility-commands",
        include_str!("../../site/content/docs/cli/utility-commands.md"),
    ),
    ("cli/workspace", include_str!("../../site/content/docs/cli/workspace.md")),
    (
        "contributing/_index",
        include_str!("../../site/content/docs/contributing/_index.md"),
    ),
    (
        "contributing/agent-orientation",
        include_str!("../../site/content/docs/contributing/agent-orientation.md"),
    ),
    (
        "contributing/api-coverage",
        include_str!("../../site/content/docs/contributing/api-coverage.md"),
    ),
    (
        "contributing/application-kernel",
        include_str!("../../site/content/docs/contributing/application-kernel.md"),
    ),
    (
        "contributing/architecture",
        include_str!("../../site/content/docs/contributing/architecture.md"),
    ),
    (
        "contributing/audio-engine",
        include_str!("../../site/content/docs/contributing/audio-engine.md"),
    ),
    (
        "contributing/audio-graph",
        include_str!("../../site/content/docs/contributing/audio-graph.md"),
    ),
    (
        "contributing/benchmarks",
        include_str!("../../site/content/docs/contributing/benchmarks.md"),
    ),
    (
        "contributing/building-and-testing",
        include_str!("../../site/content/docs/contributing/building-and-testing.md"),
    ),
    (
        "contributing/gpu",
        include_str!("../../site/content/docs/contributing/gpu.md"),
    ),
    (
        "contributing/input-runtime",
        include_str!("../../site/content/docs/contributing/input-runtime.md"),
    ),
    (
        "contributing/localization",
        include_str!("../../site/content/docs/contributing/localization.md"),
    ),
    (
        "contributing/luau-style",
        include_str!("../../site/content/docs/contributing/luau-style.md"),
    ),
    (
        "contributing/releasing",
        include_str!("../../site/content/docs/contributing/releasing.md"),
    ),
    (
        "contributing/render-graph",
        include_str!("../../site/content/docs/contributing/render-graph.md"),
    ),
    (
        "contributing/script-domains",
        include_str!("../../site/content/docs/contributing/script-domains.md"),
    ),
    (
        "contributing/shader-ir",
        include_str!("../../site/content/docs/contributing/shader-ir.md"),
    ),
    ("cookbook/_index", include_str!("../../site/content/docs/cookbook/_index.md")),
    (
        "cookbook/configuration",
        include_str!("../../site/content/docs/cookbook/configuration.md"),
    ),
    (
        "cookbook/generate-text",
        include_str!("../../site/content/docs/cookbook/generate-text.md"),
    ),
    (
        "cookbook/graphics-settings",
        include_str!("../../site/content/docs/cookbook/graphics-settings.md"),
    ),
    (
        "cookbook/headless",
        include_str!("../../site/content/docs/cookbook/headless.md"),
    ),
    (
        "cookbook/http-get",
        include_str!("../../site/content/docs/cookbook/http-get.md"),
    ),
    (
        "cookbook/inspect-package",
        include_str!("../../site/content/docs/cookbook/inspect-package.md"),
    ),
    (
        "cookbook/json-report",
        include_str!("../../site/content/docs/cookbook/json-report.md"),
    ),
    (
        "cookbook/model-beside-audio",
        include_str!("../../site/content/docs/cookbook/model-beside-audio.md"),
    ),
    (
        "cookbook/multi-package",
        include_str!("../../site/content/docs/cookbook/multi-package.md"),
    ),
    (
        "cookbook/named-event",
        include_str!("../../site/content/docs/cookbook/named-event.md"),
    ),
    (
        "cookbook/offline-audio",
        include_str!("../../site/content/docs/cookbook/offline-audio.md"),
    ),
    (
        "cookbook/safe-write",
        include_str!("../../site/content/docs/cookbook/safe-write.md"),
    ),
    (
        "cookbook/score-rows",
        include_str!("../../site/content/docs/cookbook/score-rows.md"),
    ),
    ("cookbook/window", include_str!("../../site/content/docs/cookbook/window.md")),
    ("cookbook/worker", include_str!("../../site/content/docs/cookbook/worker.md")),
    (
        "getting-started/_index",
        include_str!("../../site/content/docs/getting-started/_index.md"),
    ),
    (
        "getting-started/application-lifecycle",
        include_str!("../../site/content/docs/getting-started/application-lifecycle.md"),
    ),
    (
        "getting-started/authority",
        include_str!("../../site/content/docs/getting-started/authority.md"),
    ),
    (
        "getting-started/debugging",
        include_str!("../../site/content/docs/getting-started/debugging.md"),
    ),
    (
        "getting-started/editor-setup",
        include_str!("../../site/content/docs/getting-started/editor-setup.md"),
    ),
    (
        "getting-started/first-application",
        include_str!("../../site/content/docs/getting-started/first-application.md"),
    ),
    (
        "getting-started/first-package",
        include_str!("../../site/content/docs/getting-started/first-package.md"),
    ),
    (
        "getting-started/first-workspace",
        include_str!("../../site/content/docs/getting-started/first-workspace.md"),
    ),
    (
        "getting-started/install",
        include_str!("../../site/content/docs/getting-started/install.md"),
    ),
    (
        "getting-started/luau-basics",
        include_str!("../../site/content/docs/getting-started/luau-basics.md"),
    ),
    (
        "getting-started/mental-model",
        include_str!("../../site/content/docs/getting-started/mental-model.md"),
    ),
    (
        "getting-started/modules-and-layers",
        include_str!("../../site/content/docs/getting-started/modules-and-layers.md"),
    ),
    (
        "getting-started/next-steps",
        include_str!("../../site/content/docs/getting-started/next-steps.md"),
    ),
    (
        "getting-started/reading-a-package",
        include_str!("../../site/content/docs/getting-started/reading-a-package.md"),
    ),
    (
        "getting-started/testing",
        include_str!("../../site/content/docs/getting-started/testing.md"),
    ),
    (
        "reference/_index",
        include_str!("../../site/content/docs/reference/_index.md"),
    ),
    (
        "reference/capabilities",
        include_str!("../../site/content/docs/reference/capabilities.md"),
    ),
    (
        "reference/deployment",
        include_str!("../../site/content/docs/reference/deployment.md"),
    ),
    (
        "reference/glossary",
        include_str!("../../site/content/docs/reference/glossary.md"),
    ),
    (
        "reference/manifest",
        include_str!("../../site/content/docs/reference/manifest.md"),
    ),
    (
        "reference/troubleshooting",
        include_str!("../../site/content/docs/reference/troubleshooting.md"),
    ),
    (
        "scripting/_index",
        include_str!("../../site/content/docs/scripting/_index.md"),
    ),
    (
        "scripting/applications",
        include_str!("../../site/content/docs/scripting/applications.md"),
    ),
    (
        "scripting/built-in-modules",
        include_str!("../../site/content/docs/scripting/built-in-modules.md"),
    ),
    (
        "scripting/files-toml-regex",
        include_str!("../../site/content/docs/scripting/files-toml-regex.md"),
    ),
    ("scripting/intro", include_str!("../../site/content/docs/scripting/intro.md")),
    (
        "scripting/jsl-and-l3i",
        include_str!("../../site/content/docs/scripting/jsl-and-l3i.md"),
    ),
    (
        "scripting/learning-path",
        include_str!("../../site/content/docs/scripting/learning-path.md"),
    ),
    (
        "scripting/luau-pitfalls",
        include_str!("../../site/content/docs/scripting/luau-pitfalls.md"),
    ),
    (
        "scripting/packages",
        include_str!("../../site/content/docs/scripting/packages.md"),
    ),
    (
        "scripting/performance",
        include_str!("../../site/content/docs/scripting/performance.md"),
    ),
];
