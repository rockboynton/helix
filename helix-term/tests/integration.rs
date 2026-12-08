#[cfg(feature = "integration")]
mod test {
    mod helpers;

    use helix_core::{syntax::config::AutoPairConfig, Selection};
    use helix_term::config::Config;

    use indoc::indoc;

    use self::helpers::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn hello_world() -> anyhow::Result<()> {
        test(("#[\n|]#", "ihello world<esc>", "hello world#[|\n]#")).await?;
        Ok(())
    }

    mod auto_pairs;
    mod command_line;
    mod commands;
    mod diagnostics;
    #[cfg(feature = "steel")]
    mod diff_render_config;
    mod diff_review;
    mod file_diff;
    mod file_watching;
    mod folding;
    mod movement;
    mod pager;
    mod picker_runtime;
    mod semantic_tokens;
    mod splits;
}
