use super::helpers::AppBuilder;
use helix_core::diagnostic::{DiagnosticProvider, LanguageServerId};
use helix_lsp::{jsonrpc, lsp, Call, OffsetEncoding};
use helix_view::Document;

#[tokio::test(flavor = "multi_thread")]
async fn exit_clears_diagnostics_for_an_unregistered_language_server() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("source.rs");
    std::fs::write(&path, "fn main() {}\n")?;
    let mut app = AppBuilder::new().with_file(&path, None).build()?;
    let doc_id = app.editor.document_id_by_path(&path).unwrap();

    // A restart removes the old server from the registry before its exit notification arrives.
    let server_id = LanguageServerId::default();
    let provider = DiagnosticProvider::Lsp {
        server_id,
        identifier: None,
    };
    let diagnostic = lsp::Diagnostic::new_simple(lsp::Range::default(), "stale diagnostic".into());
    let doc = app.editor.document_mut(doc_id).unwrap();
    let uri = doc.uri().unwrap();
    let displayed = Document::lsp_diagnostic_to_diagnostic(
        doc.text(),
        doc.language_config(),
        &diagnostic,
        provider.clone(),
        OffsetEncoding::Utf8,
    )
    .unwrap();
    doc.replace_diagnostics([displayed], &[], None);
    app.editor
        .diagnostics
        .insert(uri.clone(), vec![(diagnostic, provider)]);

    app.handle_language_server_message(
        Call::Notification(jsonrpc::Notification {
            jsonrpc: None,
            method: "exit".into(),
            params: jsonrpc::Params::None,
        }),
        server_id,
    )
    .await;

    assert!(app
        .editor
        .document(doc_id)
        .unwrap()
        .diagnostics()
        .is_empty());
    assert!(!app.editor.diagnostics.contains_key(&uri));
    Ok(())
}
