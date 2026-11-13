use super::helpers;
use helix_core::{Rope, Transaction};
use std::{path::PathBuf, time::Duration};

async fn exercise(mode: &str) -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source.rs");
    let log = directory.path().join("requests.jsonl");
    std::fs::write(&source, "fn foo() {}\n")?;
    let server =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../contrib/semantic-token-test-server.py");
    let overrides = format!(
        r#"
[language-server.semantic-test]
command = "python3"
args = [{server:?}, {mode:?}, {log:?}]
[[language]]
name = "rust"
language-servers = ["semantic-test"]
"#
    );
    let mut config = helpers::test_config();
    config.editor.lsp.enable = true;
    config.editor.lsp.shared = false;
    let mut app = helpers::AppBuilder::new()
        .with_config(config)
        .with_lang_loader(helpers::test_syntax_loader(Some(overrides)))
        .with_file(&source, None)
        .build()?;
    let id = app.editor.document_id_by_path(&source).unwrap();
    let color = helix_view::graphics::Color::Rgb(17, 34, 51);
    app.editor.theme.set(
        "type".into(),
        helix_view::graphics::Style::default().fg(color),
    );
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut input = tokio_stream::wrappers::UnboundedReceiverStream::new(rx);
    for expected in ["foo", "bar"] {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            tokio::time::sleep(Duration::from_millis(20)).await;
            anyhow::ensure!(
                tokio::time::timeout(
                    Duration::from_secs(3),
                    app.event_loop_until_idle(&mut input)
                )
                .await?,
                "editor exited"
            );
            let doc = app.editor.document(id).unwrap();
            if doc.semantic_highlights.iter().any(|span| {
                span.scope == "type" && doc.text().slice(span.range.clone()).to_string() == expected
            }) {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "no semantic color for {expected} ({mode})"
            );
        }
        let surface = app.test_surface();
        let mut found = false;
        for y in surface.area.top()..surface.area.bottom() {
            for x in surface.area.left()..surface.area.right().saturating_sub(2) {
                let word: String = (0..3)
                    .map(|offset| surface[(x + offset, y)].symbol.as_str())
                    .collect();
                if word == expected {
                    assert_eq!(
                        surface[(x, y)].fg,
                        color,
                        "semantic style must override Tree-sitter on the rendered surface"
                    );
                    found = true;
                }
            }
        }
        assert!(found, "semantic symbol must be visible");
        if expected == "foo" {
            let view = app.editor.tree.focus;
            let doc = app.editor.document_mut(id).unwrap();
            // An edit before the token keeps its color at the moved position.
            let insert = Transaction::change(doc.text(), [(0, 0, Some("\n".into()))].into_iter());
            doc.apply(&insert, view);
            assert!(
                doc.semantic_highlights
                    .iter()
                    .any(|span| span.scope == "type"
                        && doc.text().slice(span.range.clone()) == "foo"),
                "an edit outside a span must keep it on screen"
            );
            // An edit that renames the token keeps its color on the new name
            // until the server replies.
            let replacement = Rope::from_str("// 😀\nfn bar() {}\n");
            let edit: Transaction = helix_core::diff::compare_ropes(doc.text(), &replacement);
            doc.apply(&edit, view);
            assert_eq!(
                doc.semantic_highlights
                    .iter()
                    .map(|span| doc.text().slice(span.range.clone()).to_string())
                    .collect::<Vec<_>>(),
                ["bar"],
                "an edited span must resize and keep its color"
            );
            // Remove the mapped span, so that the next loop sees the server reply.
            doc.semantic_highlights.clear();
        }
    }
    let messages = std::fs::read_to_string(log)?;
    let messages = messages
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let init = messages
        .iter()
        .find(|msg| msg["method"] == "initialize")
        .unwrap();
    assert_eq!(
        init["params"]["capabilities"]["textDocument"]["semanticTokens"]["augmentsSyntaxTokens"],
        true
    );
    assert_eq!(
        init["params"]["capabilities"]["workspace"]["semanticTokens"]["refreshSupport"],
        true
    );
    let method = format!("textDocument/semanticTokens/{mode}");
    assert!(
        messages
            .iter()
            .filter(|msg| msg["method"] == method)
            .count()
            >= 2
    );
    assert!(messages
        .iter()
        .any(|msg| msg["id"] == "semantic-refresh" && msg.get("result").is_some()));
    helpers::test_key_sequence(&mut app, Some(":qa!<ret>"), None, true).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn semantic_tokens_full_round_trip_updates_after_edit_and_refresh() -> anyhow::Result<()> {
    exercise("full").await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn semantic_tokens_range_only_server_round_trip() -> anyhow::Result<()> {
    exercise("range").await
}

/// A semantic token can cover a space. The visible space symbol must keep the
/// whitespace color, as it does inside a Tree-sitter highlight.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn semantic_tokens_keep_whitespace_style() -> anyhow::Result<()> {
    use helix_view::editor::{WhitespaceRender, WhitespaceRenderValue};
    use helix_view::graphics::{Color, Style};
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source.rs");
    let log = directory.path().join("requests.jsonl");
    // The fixture server colors the three characters after "fn ": "a b".
    std::fs::write(&source, "fn a b\n")?;
    let server =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../contrib/semantic-token-test-server.py");
    let overrides = format!(
        r#"
[language-server.semantic-test]
command = "python3"
args = [{server:?}, "full", {log:?}]
[[language]]
name = "rust"
language-servers = ["semantic-test"]
"#
    );
    let mut config = helpers::test_config();
    config.editor.lsp.enable = true;
    config.editor.lsp.shared = false;
    config.editor.whitespace.render = WhitespaceRender::Basic(WhitespaceRenderValue::All);
    let mut app = helpers::AppBuilder::new()
        .with_config(config)
        .with_lang_loader(helpers::test_syntax_loader(Some(overrides)))
        .with_file(&source, None)
        .build()?;
    let id = app.editor.document_id_by_path(&source).unwrap();
    let token = Color::Rgb(17, 34, 51);
    let whitespace = Color::Rgb(68, 85, 102);
    app.editor
        .theme
        .set("type".into(), Style::default().fg(token));
    app.editor.theme.set(
        "ui.virtual.whitespace".into(),
        Style::default().fg(whitespace),
    );
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut input = tokio_stream::wrappers::UnboundedReceiverStream::new(rx);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !app
        .editor
        .document(id)
        .unwrap()
        .semantic_highlights
        .iter()
        .any(|span| span.range == (3..6))
    {
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "no semantic color for \"a b\""
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        anyhow::ensure!(
            tokio::time::timeout(
                Duration::from_secs(3),
                app.event_loop_until_idle(&mut input)
            )
            .await?,
            "editor exited"
        );
    }
    let surface = app.test_surface();
    let row = (surface.area.top()..surface.area.bottom())
        .find(|&y| {
            let line: String = (surface.area.left()..surface.area.right())
                .map(|x| surface[(x, y)].symbol.as_str())
                .collect();
            line.contains("a·b")
        })
        .expect("the token line must be visible");
    let x = (surface.area.left()..surface.area.right())
        .find(|&x| {
            surface[(x, row)].symbol.as_str() == "a" && surface[(x + 1, row)].symbol.as_str() == "·"
        })
        .unwrap();
    assert_eq!(surface[(x, row)].fg, token, "the token keeps its color");
    assert_eq!(
        surface[(x + 1, row)].fg,
        whitespace,
        "a space inside a semantic token keeps the whitespace color"
    );
    helpers::test_key_sequence(&mut app, Some(":qa!<ret>"), None, true).await?;
    Ok(())
}

/// Optional native check against a real server, never the developer's project.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn semantic_tokens_real_rust_analyzer() -> anyhow::Result<()> {
    let Ok(server) = std::env::var("RUST_ANALYZER") else {
        eprintln!("set RUST_ANALYZER to run the real-server semantic-token check");
        return Ok(());
    };
    let directory = tempfile::tempdir()?;
    std::fs::create_dir(directory.path().join("src"))?;
    std::fs::write(
        directory.path().join("Cargo.toml"),
        "[package]\nname='semantic-fixture'\nversion='0.1.0'\nedition='2021'\n",
    )?;
    let source = directory.path().join("src/main.rs");
    std::fs::write(&source, "struct Thing { value: i32 }\nfn main() { let item = Thing { value: 1 }; let result = item.value; }\n")?;
    let overrides = format!(
        r#"
[language-server.semantic-real]
command = {server:?}
config = {{ cargo = {{ extraArgs = ["--offline"], buildScripts = {{ enable = false }} }}, procMacro = {{ enable = false }}, checkOnSave = false }}
[[language]]
name = "rust"
roots = ["Cargo.toml"]
language-servers = ["semantic-real"]
"#
    );
    let mut config = helpers::test_config();
    config.editor.lsp.enable = true;
    config.editor.lsp.shared = false;
    let mut app = helpers::AppBuilder::new()
        .with_config(config)
        .with_lang_loader(helpers::test_syntax_loader(Some(overrides)))
        .with_file(&source, None)
        .build()?;
    let id = app.editor.document_id_by_path(&source).unwrap();
    let (_tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut input = tokio_stream::wrappers::UnboundedReceiverStream::new(rx);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        anyhow::ensure!(
            tokio::time::timeout(
                Duration::from_secs(3),
                app.event_loop_until_idle(&mut input)
            )
            .await?,
            "editor exited"
        );
        let doc = app.editor.document(id).unwrap();
        let has = |name: &str, scope: &str| {
            doc.semantic_highlights.iter().any(|span| {
                span.scope == scope && doc.text().slice(span.range.clone()).to_string() == name
            })
        };
        if has("Thing", "type") && has("value", "variable.other.member") {
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "real rust-analyzer did not classify struct and field: {:?}",
            doc.semantic_highlights
        );
    }
    helpers::test_key_sequence(&mut app, Some(":qa!<ret>"), None, true).await?;
    Ok(())
}
