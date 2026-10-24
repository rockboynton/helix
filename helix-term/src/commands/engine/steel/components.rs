use std::{collections::HashMap, str::FromStr, sync::Arc};

use helix_core::Position;
use helix_view::{
    editor::StatusLineElement,
    extension::steel_implementations::CustomStatusElement,
    graphics::{Color, CursorKind, Margin, Rect, UnderlineStyle},
    input::{Event, KeyEvent, MouseButton, MouseEvent},
    keyboard::{KeyCode, KeyModifiers},
    theme::{Modifier, Style, Theme},
    Editor, ViewId,
};
use steel::{
    rvals::{as_underlying_type, AsRefSteelVal, Custom, FromSteelVal, IntoSteelVal, SteelString},
    steel_vm::{builtin::BuiltInModule, engine::Engine, register_fn::RegisterFn},
    steelerr, RootedSteelVal, SteelErr, SteelVal,
};
use tokio::sync::Mutex;
use tui::{
    buffer::Buffer,
    text::{Span, Spans, Text},
    widgets::{self, Block, BorderType, Borders, ListItem, Paragraph, Widget, Wrap},
};

use crate::{
    commands::{
        engine::steel::{
            configure_lsp_builtins, generate_module, BoxDynComponent, HelixConfiguration, CONFIG,
        },
        Context,
    },
    compositor::{self, Component},
    ui::{self, overlay::overlaid},
};

use super::{
    enter_engine, format_docstring, is_current_generation, load_generation,
    present_error_inside_engine_context, with_context_guard, WrappedDynComponent, CTX,
};

/// Generic plugin Markdown popup with explicit, keyboard-openable HTTPS links.
/// Only user input opens a URL; rendering reads already-prepared text.
struct LinkedMarkdown {
    markdown: ui::Markdown,
    content: String,
    links: Vec<(String, String)>,
    selected: usize,
    keybindings: HashMap<char, (usize, RootedSteelVal)>,
    actions: Vec<(char, String)>,
    previous_view: Option<(Box<LinkedMarkdown>, usize)>,
}

impl LinkedMarkdown {
    fn switch_view(&mut self, next: Self, scroll: usize) {
        let previous = std::mem::replace(self, next);
        self.previous_view = Some((Box::new(previous), scroll));
    }

    fn restore_view(&mut self) -> Option<usize> {
        let (previous, scroll) = self.previous_view.take()?;
        *self = *previous;
        Some(scroll)
    }

    fn update_view(&mut self, mut next: Self) {
        next.preserve_selection(self);
        next.previous_view = self.previous_view.take();
        *self = next;
    }

    fn sync_content(&mut self) {
        self.markdown.contents.clone_from(&self.content);
    }

    fn action_row(&self, theme: Option<&Theme>) -> Text<'_> {
        let normal = theme.map(|t| t.get("ui.text")).unwrap_or_default();
        let selected = theme.map(|t| t.get("ui.menu.selected")).unwrap_or_default();
        let mut spans = Vec::new();
        // Keep the selected link visible even with many associated PRs.
        let start = self
            .selected
            .saturating_sub(1)
            .min(self.links.len().saturating_sub(3));
        if start > 0 {
            spans.push(Span::styled("...", normal));
        }
        for (index, (label, _)) in self.links.iter().enumerate().skip(start).take(3) {
            if !spans.is_empty() {
                spans.push(Span::styled(" | ", normal));
            }
            if index == self.selected {
                spans.push(Span::styled(
                    format!("[{label}]"),
                    selected.add_modifier(Modifier::BOLD),
                ));
            } else {
                spans.push(Span::styled(label.as_str(), normal));
            }
        }
        if start + 3 < self.links.len() {
            spans.push(Span::styled(" | ...", normal));
        }
        for (key, label) in &self.actions {
            if !spans.is_empty() {
                spans.push(Span::styled(" | ", normal));
            }
            spans.push(Span::styled(format!("{key} {label}"), normal));
        }
        if spans.is_empty() {
            Text::default()
        } else {
            Text::from(Spans::from(spans))
        }
    }

    fn action_height(&self, width: u16) -> u16 {
        if self.links.is_empty() && self.actions.is_empty() {
            return 0;
        }
        let actions = self.action_row(None);
        let (_, height) = Paragraph::new(&actions)
            .wrap(Wrap { trim: false })
            .required_size(width.saturating_sub(2));
        height.saturating_add(2)
    }

    fn render_actions(&self, area: Rect, frame: &mut Buffer, theme: &Theme) -> Rect {
        let height = self
            .action_height(area.width)
            .min(area.height.saturating_sub(3));
        let body = Rect {
            height: area.height.saturating_sub(height),
            ..area
        };
        if height == 0 || area.width <= 2 {
            return body;
        }
        let footer = Rect::new(area.x, body.bottom(), area.width, height);
        let separator = "-".repeat(footer.width.saturating_sub(2) as usize);
        frame.set_stringn(
            footer.x + 1,
            footer.y,
            &separator,
            footer.width.saturating_sub(2) as usize,
            theme.get("ui.window"),
        );
        let actions = self.action_row(Some(theme));
        Paragraph::new(&actions)
            .wrap(Wrap { trim: false })
            .render(footer.inner(Margin::all(1)), frame);
        body
    }

    fn cycle_link(&mut self, backwards: bool) {
        if self.links.is_empty() {
            return;
        }
        let step = if backwards { self.links.len() - 1 } else { 1 };
        self.selected = (self.selected + step) % self.links.len();
    }

    fn selected_link(&self) -> Option<&str> {
        self.links.get(self.selected).map(|(_, url)| url.as_str())
    }

    fn preserve_selection(&mut self, previous: &Self) {
        let Some((_, selected_url)) = previous.links.get(previous.selected) else {
            return;
        };
        if let Some(index) = self.links.iter().position(|(_, url)| url == selected_url) {
            self.selected = index;
        }
    }
}

impl Component for LinkedMarkdown {
    fn render(&mut self, area: Rect, frame: &mut Buffer, ctx: &mut compositor::Context) {
        let body = self.render_actions(area, frame, &ctx.editor.theme);
        self.markdown.render(body, frame, ctx);
    }

    fn required_size(&mut self, viewport: (u16, u16)) -> Option<(u16, u16)> {
        // Keep a stable wrapping width, but fit the height to actual content.
        // The outer popup retains selection/scroll and caps long content itself.
        let width = viewport.0.min(72);
        let (_, text_height) = self.markdown.required_size((width, viewport.1))?;
        Some((width, text_height.saturating_add(self.action_height(width))))
    }

    fn handle_event(
        &mut self,
        event: &Event,
        ctx: &mut compositor::Context,
    ) -> compositor::EventResult {
        let Event::Key(key) = event else {
            return compositor::EventResult::Ignored(None);
        };
        match key.code {
            KeyCode::Tab if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT => {
                // Consume Tab even while loading, rather than passing it to the editor.
                self.cycle_link(key.modifiers == KeyModifiers::SHIFT);
                compositor::EventResult::Consumed(None)
            }
            KeyCode::Enter if key.modifiers.is_empty() && !self.links.is_empty() => {
                if let Err(error) = open::that_detached(&self.links[self.selected].1) {
                    ctx.editor
                        .set_error(format!("Could not open link: {error}"));
                }
                compositor::EventResult::Consumed(None)
            }
            KeyCode::Char('c') if key.modifiers.is_empty() => {
                if let Some(url) = self.selected_link() {
                    copy_text(ctx.editor, url, "Link");
                } else {
                    ctx.editor.set_status("No active link to copy");
                }
                compositor::EventResult::Consumed(None)
            }
            KeyCode::Char(c) if key.modifiers.is_empty() && self.keybindings.contains_key(&c) => {
                let (generation, callback) = &self.keybindings[&c];
                if is_current_generation(*generation) {
                    let callback = callback.value().clone();
                    let mut context = with_context_guard(ctx);
                    let result = enter_engine(|engine| {
                        engine
                            .with_mut_reference::<Context, Context>(&mut context)
                            .consume_once(move |engine, arguments| {
                                engine.update_value(CTX, arguments.into_iter().next().unwrap());
                                engine.call_function_with_args_from_mut_slice(callback, &mut [])
                            })
                    });
                    if let Err(error) = result {
                        context
                            .editor
                            .set_error(format!("Popup action failed: {error}"));
                    }
                }
                compositor::EventResult::Consumed(None)
            }
            _ => compositor::EventResult::Ignored(None),
        }
    }
}

fn copy_text(editor: &mut Editor, text: &str, label: &str) {
    // Always retain a local yank even when the system clipboard is unavailable.
    if let Err(error) = editor.registers.write('"', vec![text.to_owned()]) {
        editor.set_error(format!("Could not yank {label}: {error}"));
        return;
    }
    if editor.registers.clipboard_provider_name() == "none" {
        editor.set_status(format!("{label} yanked; system clipboard disabled"));
        return;
    }
    match editor.registers.write('+', vec![text.to_owned()]) {
        Ok(()) => editor.set_status(format!("{label} copied to yank register and clipboard")),
        Err(_) => editor.set_status(format!("{label} yanked; system clipboard unavailable")),
    }
}

fn take_popup_view(component: &mut WrappedDynComponent) -> Option<LinkedMarkdown> {
    component
        .inner
        .take()?
        .as_boxed_any()
        .downcast::<ui::Popup<LinkedMarkdown>>()
        .ok()
        .map(|popup| (*popup).into_contents())
}

fn safe_link(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    url.len() <= 4096
        && !url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        && !authority.is_empty()
        && authority
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-:[]".contains(&c))
}

fn markdown_code_block(language: String, body: String) -> anyhow::Result<String> {
    anyhow::ensure!(
        language
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)),
        "Invalid code language"
    );
    let (mut run, mut longest) = (0, 2);
    for c in body.bytes() {
        run = if c == b'`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    Ok(format!("{fence}{language}\n{body}\n{fence}"))
}

#[cfg(test)]
mod linked_markdown_tests {
    use super::{safe_link, LinkedMarkdown};

    #[test]
    fn fenced_diff_cannot_escape_its_code_block() {
        let block = super::markdown_code_block("diff".into(), "+```\n".into()).unwrap();
        assert!(block.starts_with("````diff\n"));
        assert!(block.ends_with("````"));
        assert!(super::markdown_code_block("diff\n# injected".into(), String::new()).is_err());
    }

    #[test]
    fn diff_round_trip_restores_original_view_selection_and_scroll() {
        let mut view = popup(&[
            ("Commit", "https://github.com/o/r/commit/abc"),
            ("PR", "https://github.com/o/r/pull/123"),
        ]);
        view.content = "Original blame".into();
        view.cycle_link(false);
        for _ in 0..3 {
            view.switch_view(popup(&[]), 3);
            let mut loaded = popup(&[]);
            loaded.content = "Loaded diff".into();
            view.update_view(loaded);
            assert_eq!(view.restore_view(), Some(3));
            assert_eq!(view.content, "Original blame");
            assert_eq!(
                view.selected_link(),
                Some("https://github.com/o/r/pull/123")
            );
            assert!(view.previous_view.is_none());
        }
        assert_eq!(view.restore_view(), None);
    }

    #[test]
    fn copy_uses_the_active_link_after_tab_selection() {
        let mut popup = popup(&[
            ("Commit", "https://github.com/o/r/commit/abc"),
            ("PR", "https://github.com/o/r/pull/123"),
        ]);
        assert_eq!(
            popup.selected_link(),
            Some("https://github.com/o/r/commit/abc")
        );
        popup.cycle_link(false);
        assert_eq!(
            popup.selected_link(),
            Some("https://github.com/o/r/pull/123")
        );
        assert_eq!(self::popup(&[]).selected_link(), None);
    }

    fn popup(links: &[(&str, &str)]) -> LinkedMarkdown {
        let mut popup = LinkedMarkdown {
            markdown: crate::ui::Markdown::new(
                String::new(),
                std::sync::Arc::new(arc_swap::ArcSwap::from_pointee(
                    helix_core::syntax::Loader::default(),
                )),
            )
            .compact(),
            content: "Long commit body\n".repeat(100),
            links: links
                .iter()
                .map(|(label, url)| (label.to_string(), url.to_string()))
                .collect(),
            selected: 0,
            keybindings: Default::default(),
            actions: Vec::new(),
            previous_view: None,
        };
        popup.sync_content();
        popup
    }

    #[test]
    fn tab_selection_is_visible_in_action_row_and_cycles_both_ways() {
        let mut popup = popup(&[
            ("PR #123", "https://github.com/o/r/pull/123"),
            ("Commit", "https://github.com/o/r/commit/abc"),
        ]);
        assert_eq!(action_text(&popup), "[PR #123] | Commit");
        assert!(popup.markdown.contents.starts_with("Long commit body"));
        assert!(!popup.markdown.contents.contains("https://"));
        popup.cycle_link(false);
        assert_eq!(popup.selected, 1);
        assert_eq!(action_text(&popup), "PR #123 | [Commit]");
        popup.cycle_link(false);
        assert_eq!(popup.selected, 0);
        popup.cycle_link(true);
        assert_eq!(popup.selected, 1);
        let mut loading = self::popup(&[]);
        loading.cycle_link(false);
        assert_eq!(loading.selected, 0);
    }

    #[test]
    fn enrichment_preserves_an_explicitly_selected_url() {
        let mut previous = popup(&[("Commit", "https://github.com/o/r/commit/abc")]);
        previous.cycle_link(false);
        let mut enriched = popup(&[
            ("PR #123", "https://github.com/o/r/pull/123"),
            ("Commit", "https://github.com/o/r/commit/abc"),
        ]);
        enriched.preserve_selection(&previous);
        assert_eq!(enriched.selected, 1);
        assert_eq!(action_text(&enriched), "PR #123 | [Commit]");
    }

    #[test]
    fn enrichment_preserves_default_selection_and_fits_content_height() {
        let previous = popup(&[("Commit", "https://github.com/o/r/commit/abc")]);
        let mut enriched = popup(&[
            ("PR", "https://github.com/o/r/pull/123"),
            ("Commit", "https://github.com/o/r/commit/abc"),
        ]);
        enriched.preserve_selection(&previous);
        assert_eq!(enriched.selected, 1);
        let mut loading = popup(&[]);
        loading.content = "Loading…".into();
        loading.sync_content();
        let loading_size =
            crate::compositor::Component::required_size(&mut loading, (80, 24)).unwrap();
        assert_eq!(loading_size, (72, 3));
        // Large content keeps a real scroll height but a constant width.
        let enriched_size =
            crate::compositor::Component::required_size(&mut enriched, (80, 24)).unwrap();
        assert_eq!(enriched_size.0, 72);
        assert!(enriched_size.1 >= 24);
    }

    fn action_text(popup: &LinkedMarkdown) -> String {
        popup
            .action_row(None)
            .lines
            .iter()
            .flat_map(|line| line.0.iter().map(|span| span.content.as_ref()))
            .collect()
    }

    #[test]
    fn action_row_keeps_labels_literal_and_wraps_in_narrow_panes() {
        let mut popup = popup(&[
            ("a1b2c3d", "https://github.com/o/r/commit/abc"),
            ("PR #123 *literal*", "https://github.com/o/r/pull/123"),
        ]);
        popup.actions = vec![('d', "diff".into()), ('y', "hash".into())];
        assert_eq!(
            action_text(&popup),
            "[a1b2c3d] | PR #123 *literal* | d diff | y hash"
        );
        assert!(popup.action_height(24) > popup.action_height(72));
        popup.cycle_link(false);
        assert_eq!(
            action_text(&popup),
            "a1b2c3d | [PR #123 *literal*] | d diff | y hash"
        );
        popup.switch_view(self::popup(&[]), 4);
        assert_eq!(popup.restore_view(), Some(4));
        assert_eq!(popup.actions, [('d', "diff".into()), ('y', "hash".into())]);
        assert_eq!(popup.selected, 1);
    }

    #[test]
    fn footer_renders_below_scrolling_body_without_clipping_wrapped_actions() {
        use helix_view::{
            graphics::{Margin, Rect},
            theme::Theme,
        };
        use tui::{
            buffer::Buffer,
            widgets::{Paragraph, Widget, Wrap},
        };
        let mut popup = popup(&[
            ("a1b2c3d", "https://github.com/o/r/commit/abc"),
            ("PR #123", "https://github.com/o/r/pull/123"),
        ]);
        popup.actions = vec![('d', "diff".into()), ('y', "hash".into())];
        for width in [24, 32, 72] {
            let area = Rect::new(0, 0, width, 12);
            let mut footers = Vec::new();
            for scroll in [0, 50] {
                let mut buffer = Buffer::empty(area);
                let body = popup.render_actions(area, &mut buffer, &Theme::default());
                let text = popup.markdown.parse(None);
                Paragraph::new(&text)
                    .wrap(Wrap { trim: false })
                    .scroll((scroll, 0))
                    .render(body.inner(Margin::all(1)), &mut buffer);
                let footer: String = (body.bottom()..area.bottom())
                    .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
                    .map(|pos| buffer[pos].symbol.as_str())
                    .collect();
                assert!(footer.contains("[a1b2c3d]"), "{footer}");
                assert!(footer.contains("y hash"), "{footer}");
                footers.push(footer);
            }
            assert_eq!(footers[0], footers[1]);
        }
    }

    #[test]
    fn many_pr_links_keep_the_selected_link_in_the_compact_row() {
        let mut popup = popup(&[]);
        popup.links = (1..=20)
            .map(|number| {
                (
                    format!("PR #{number}"),
                    format!("https://github.com/o/r/pull/{number}"),
                )
            })
            .collect();
        for selected in 0..20 {
            popup.selected = selected;
            let row = action_text(&popup);
            assert!(row.contains(&format!("[PR #{}]", selected + 1)), "{row}");
            assert!(row.len() < 50, "{row}");
        }
    }

    #[test]
    fn scheme_action_labels_reach_the_native_popup_footer() {
        use steel::{
            rvals::IntoSteelVal,
            steel_vm::{engine::Engine, register_fn::RegisterFn},
        };
        let mut popup = popup(&[]);
        popup.content = "Ready".into();
        popup.sync_content();
        let component = super::WrappedDynComponent {
            inner: Some(Box::new(crate::ui::Popup::new("test-popup", popup))),
        };
        let mut engine = Engine::new();
        engine.register_value(super::CTX, steel::SteelVal::Void);
        engine.register_value(super::CONFIG, steel::SteelVal::Void);
        engine.register_module(super::helix_component_module(false).0);
        engine.register_value("test-popup", component.into_steelval().unwrap());
        engine.register_fn(
            "test-footer",
            |component: &mut super::WrappedDynComponent| {
                let popup = component
                    .inner
                    .as_mut()
                    .unwrap()
                    .as_any_mut()
                    .downcast_mut::<crate::ui::Popup<LinkedMarkdown>>()
                    .unwrap();
                action_text(popup.contents())
            },
        );
        let result = engine
            .run(
                r#"
            (require-builtin helix/components)
            (markdown-popup-actions! test-popup (list (list #\d "diff") (list #\y "hash")))
            (test-footer test-popup)
        "#,
            )
            .unwrap();
        let text = serde_json::Value::try_from(result.last().unwrap().clone()).unwrap();
        assert_eq!(text, "d diff | y hash");
    }

    #[test]
    fn compact_popup_only_separates_heading_from_body() {
        let mut popup = popup(&[]);
        popup.content =
            "# Blame\n\nAuthor: Test\nCommit: abc\n\n## Title\n\nBody\n\nPR: verified".into();
        popup.sync_content();
        let compact = popup.markdown.parse(None);
        assert_eq!(compact.lines.len(), 9);
        let empty_rows: Vec<_> = compact
            .lines
            .iter()
            .enumerate()
            .filter_map(|(index, row)| row.0.is_empty().then_some(index))
            .collect();
        assert_eq!(empty_rows, [1, 4, 6]);
        let regular_markdown = crate::ui::Markdown::new(
            popup.content.clone(),
            std::sync::Arc::new(arc_swap::ArcSwap::from_pointee(
                helix_core::syntax::Loader::default(),
            )),
        );
        let regular = regular_markdown.parse(None);
        assert!(regular.lines.len() > compact.lines.len());
    }

    #[test]
    fn links_only_open_well_formed_https_urls_without_credentials_or_controls() {
        assert!(safe_link("https://github.com/owner/repo/pull/123"));
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://",
            "https://user:secret@github.com/",
            "https://github.com/\u{1b}[2J",
        ] {
            assert!(!safe_link(url), "accepted unsafe URL");
        }
    }
}

#[derive(Clone)]
struct AsyncReader {
    // Take that, and write it back to a terminal session that is
    // getting rendered.
    channel: Arc<Mutex<tokio::sync::mpsc::UnboundedReceiver<String>>>,
}

struct SteelSpan {
    content: String,
    style: Style,
}

impl Custom for SteelSpan {}

impl SteelSpan {
    pub fn new(content: String, style: Style) -> Self {
        Self { content, style }
    }

    pub fn get_content(&self) -> String {
        self.content.to_string()
    }

    pub fn get_style(&self) -> Style {
        self.style
    }
}

pub fn render_custom_status(
    elem: &CustomStatusElement,
    ctx: &mut compositor::Context,
    view_id: ViewId,
    focused: bool,
) -> Vec<Span<'static>> {
    // Skip rendering if the function is actually false
    if let SteelVal::BoolV(false) = elem.render.value() {
        return vec![Span::styled("#f", Style::default())];
    };

    let thunk = |engine: &mut Engine, view_id: ViewId| {
        engine.call_function_with_args_from_mut_slice(
            elem.render.value().clone(),
            &mut [view_id.into_steelval().unwrap(), SteelVal::BoolV(focused)],
        )
    };

    let mut ctx = with_context_guard(ctx);

    enter_engine(|guard| {
        match guard
            .with_mut_reference::<Context, Context>(&mut ctx)
            .consume(|engine, args| {
                let mut arg_iter = args.into_iter();

                let context = arg_iter.next().unwrap();

                engine.update_value(crate::commands::engine::steel::CTX, context);

                let spans = match (thunk)(engine, view_id) {
                    Ok(SteelVal::ListV(l)) => l,
                    Err(e) => return Err(e),
                    _ => return steelerr!(TypeMismatch => "Wrong return type for status element!"),
                };

                fn steel_to_span(val: SteelVal) -> Result<Span<'static>, SteelErr> {
                    match val {
                        SteelVal::Custom(custom) => {
                            let c = custom.write();
                            let Some(s) = steel::rvals::as_underlying_type::<SteelSpan>(c.as_ref())
                            else {
                                return steelerr!(
                                    TypeMismatch =>
                                    "Cannot convert value to Span!"
                                );
                            };
                            Ok(Span::styled(s.get_content(), s.get_style()))
                        }
                        _ => steelerr!(TypeMismatch => "not a custom type!"),
                    }
                }

                spans.into_iter().map(steel_to_span).collect()
            }) {
            Ok(ret) => ret,
            Err(e) => {
                super::present_error_inside_engine_context(&mut ctx, guard, e);
                vec![]
            }
        }
    })
}

impl AsyncReader {
    async fn read_line(self) -> Option<String> {
        let mut buf = String::new();

        let mut guard = self.channel.lock().await;

        while let Ok(v) = guard.try_recv() {
            buf.push_str(&v);
        }

        let fut = guard.recv();

        // If we haven't found any characters, just wait until we have something.
        // Otherwise, we give this a 2 ms buffer to check if more things are
        // coming through the pipe.
        if buf.is_empty() {
            let next = fut.await;

            match next {
                Some(v) => {
                    buf.push_str(&v);
                    Some(buf)
                }
                None => None,
            }
        } else {
            match tokio::time::timeout(std::time::Duration::from_millis(2), fut).await {
                Ok(Some(v)) => {
                    buf.push_str(&v);
                    Some(buf)
                }
                Ok(None) => {
                    if buf.is_empty() {
                        None
                    } else {
                        Some(buf)
                    }
                }
                Err(_) => Some(buf),
            }
        }
    }
}

impl Custom for AsyncReader {}

struct AsyncWriter {
    channel: tokio::sync::mpsc::UnboundedSender<String>,
}

impl std::io::Write for AsyncWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self
            .channel
            .send(String::from_utf8_lossy(buf).into_owned())
            .is_err()
        {
            Ok(0)
        } else {
            Ok(buf.len())
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn push_status_elem(
    cfg: &mut HelixConfiguration,
    side: String,
    elem: CustomStatusElement,
) -> Result<(), SteelErr> {
    let mut app_config = cfg.load_config();

    match side.as_str() {
        "right" => app_config
            .editor
            .statusline
            .right
            .insert(0, StatusLineElement::Custom(elem)), // insert at the front to make things nicer
        "left" => app_config
            .editor
            .statusline
            .left
            .push(StatusLineElement::Custom(elem)),
        "center" => app_config
            .editor
            .statusline
            .center
            .push(StatusLineElement::Custom(elem)),
        _ => {
            return Err(SteelErr::new(
                steel::rerrs::ErrorKind::Generic,
                format!("Failed to push! Unrecognized status section: {side}"),
            ))
        }
    }

    cfg.store_config(app_config);
    Ok(())
}
pub fn helix_component_module(generate_sources: bool) -> (BuiltInModule, String) {
    let mut module = BuiltInModule::new("helix/components");

    let mut builtin_components_module = include_str!("components.scm").to_string();

    module
        .register_fn("StatusElement?", |value: SteelVal| {
            CustomStatusElement::as_ref(&value).is_ok()
        })
        .register_fn("status-element", CustomStatusElement::new)
        .register_fn_with_ctx(CONFIG, "push-status-element!", push_status_elem)
        .register_fn("Span?", |value: SteelVal| SteelSpan::as_ref(&value).is_ok())
        .register_fn("span", SteelSpan::new)
        .register_fn("span-content", SteelSpan::get_content)
        .register_fn("span-style", SteelSpan::get_style)
        .register_fn("async-read-line", AsyncReader::read_line)
        .register_fn("make-async-reader-writer", || {
            let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();

            let writer = AsyncWriter { channel: sender };
            let reader = AsyncReader {
                channel: Arc::new(Mutex::new(receiver)),
            };

            vec![
                SteelVal::new_dyn_writer_port(writer),
                reader.into_steelval().unwrap(),
            ]
        })
        .register_fn("theme->bg", |ctx: &mut Context| {
            ctx.editor.theme.get("ui.background")
        })
        .register_fn("theme->fg", |ctx: &mut Context| {
            ctx.editor.theme.get("ui.text")
        })
        .register_fn_with_ctx(
            CTX,
            "theme-scope-ref",
            |ctx: &mut Context, scope: SteelString| ctx.editor.theme.get(scope.as_str()),
        )
        .register_fn("theme-scope", |ctx: &mut Context, scope: SteelString| {
            ctx.editor.theme.get(scope.as_str())
        })
        .register_fn("Position?", |position: SteelVal| {
            Position::as_ref(&position).is_ok()
        })
        .register_fn("Style?", |style: SteelVal| Style::as_ref(&style).is_ok())
        .register_fn("Buffer?", |value: SteelVal| {
            steel::gc::is_reference_type::<Buffer>(&value)
        })
        .register_fn("buffer-area", |buffer: &mut Buffer| buffer.area)
        .register_fn("frame-set-string!", buffer_set_string)
        .register_fn("SteelEventResult?", |value: SteelVal| {
            SteelEventResult::as_ref(&value).is_ok()
        })
        .register_fn("new-component!", SteelDynamicComponent::new_dyn)
        .register_fn("position", Position::new)
        .register_fn("position-row", |position: &Position| position.row)
        .register_fn("position-col", |position: &Position| position.col)
        .register_fn(
            "set-position-row!",
            |position: &mut Position, row: usize| {
                position.row = row;
            },
        )
        .register_fn(
            "set-position-col!",
            |position: &mut Position, col: usize| {
                position.col = col;
            },
        )
        .register_fn("Rect?", |value: SteelVal| Rect::as_ref(&value).is_ok())
        .register_fn("area", helix_view::graphics::Rect::new)
        .register_fn("area-x", |area: &helix_view::graphics::Rect| area.x)
        .register_fn("area-y", |area: &helix_view::graphics::Rect| area.y)
        .register_fn("area-width", |area: &helix_view::graphics::Rect| area.width)
        .register_fn("area-height", |area: &helix_view::graphics::Rect| {
            area.height
        })
        .register_fn(
            "render-native-component",
            |this: &mut WrappedDynComponent,
             area: helix_view::graphics::Rect,
             frame: &mut Buffer,
             ctx: &mut Context| {
                if let Some(inner) = &mut this.inner {
                    let mut ctx = compositor::Context {
                        editor: ctx.editor,
                        scroll: None,
                        jobs: ctx.jobs,
                    };

                    inner.render(area, frame, &mut ctx);
                }
            },
        )
        .register_fn(
            "native-component-required-size",
            |this: &mut WrappedDynComponent, viewport: (u16, u16)| -> Option<(u16, u16)> {
                if let Some(inner) = &mut this.inner {
                    return inner.required_size(viewport);
                }

                None
            },
        )
        .register_fn("markdown-code-block", markdown_code_block)
        .register_fn_with_ctx(
            CTX,
            "copy-text!",
            |ctx: &mut Context, text: String, label: String| {
                copy_text(ctx.editor, &text, &label);
            },
        )
        .register_fn_with_ctx(
            CTX,
            "markdown-component",
            |ctx: &mut Context, contents: String| {
                let markdown = ui::Markdown::new(contents, ctx.editor.syn_loader.clone());

                WrappedDynComponent {
                    inner: Some(Box::new(markdown)),
                }
            },
        )
        .register_fn_with_ctx(
            CTX,
            "markdown-popup",
            |ctx: &mut Context,
             contents: String,
             links: Vec<(String, String)>|
             -> anyhow::Result<WrappedDynComponent> {
                anyhow::ensure!(
                    links.iter().all(|(_, url)| safe_link(url)),
                    "Popup links must be HTTPS URLs without control characters"
                );
                let content: String = contents
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
                    .collect();
                let links = links
                    .into_iter()
                    .map(|(label, url)| (label.chars().filter(|c| !c.is_control()).collect(), url))
                    .collect();
                let mut markdown = LinkedMarkdown {
                    markdown: ui::Markdown::new(content.clone(), ctx.editor.syn_loader.clone())
                        .compact(),
                    content,
                    links,
                    selected: 0,
                    keybindings: HashMap::new(),
                    actions: Vec::new(),
                    previous_view: None,
                };
                markdown.sync_content();
                Ok(WrappedDynComponent {
                    inner: Some(Box::new(
                        ui::Popup::new("steel-markdown-links", markdown)
                            .prefer_more_space()
                            .auto_close(true),
                    )),
                })
            },
        )
        .register_fn(
            "markdown-popup-actions!",
            |component: &mut WrappedDynComponent, actions: Vec<(char, String)>| {
                if let Some(popup) = component.inner.as_mut().and_then(|inner| {
                    inner
                        .as_any_mut()
                        .downcast_mut::<ui::Popup<LinkedMarkdown>>()
                }) {
                    popup.contents_mut().actions = actions
                        .into_iter()
                        .map(|(key, label)| {
                            (key, label.chars().filter(|c| !c.is_control()).collect())
                        })
                        .collect();
                }
            },
        )
        .register_fn(
            "markdown-popup-keybinding!",
            |component: &mut WrappedDynComponent,
             key: char,
             callback: SteelVal|
             -> anyhow::Result<()> {
                let popup = component
                    .inner
                    .as_mut()
                    .and_then(|inner| {
                        inner
                            .as_any_mut()
                            .downcast_mut::<ui::Popup<LinkedMarkdown>>()
                    })
                    .ok_or_else(|| anyhow::anyhow!("Expected a linked Markdown popup"))?;
                popup
                    .contents_mut()
                    .keybindings
                    .insert(key, (load_generation(), callback.as_rooted()));
                Ok(())
            },
        )
        .register_fn_with_ctx(
            CTX,
            "update-markdown-popup!",
            |ctx: &mut Context, component: &mut WrappedDynComponent| {
                let Some(next) = take_popup_view(component) else {
                    return;
                };
                ctx.jobs.local_callback(async move {
                    let callback: Box<super::LocalJobCallback> =
                        Box::new(move |_, compositor, _| {
                            // A late network reply must never reopen a dismissed popup.
                            if let Some(previous) = compositor
                                .find_id::<ui::Popup<LinkedMarkdown>>("steel-markdown-links")
                            {
                                previous.contents_mut().update_view(next);
                            }
                        });
                    Ok(callback)
                });
            },
        )
        .register_fn_with_ctx(
            CTX,
            "switch-markdown-popup!",
            |ctx: &mut Context, component: &mut WrappedDynComponent| {
                let Some(next) = take_popup_view(component) else {
                    return;
                };
                ctx.jobs.local_callback(async move {
                    let callback: Box<super::LocalJobCallback> =
                        Box::new(move |_, compositor, _| {
                            if let Some(popup) = compositor
                                .find_id::<ui::Popup<LinkedMarkdown>>("steel-markdown-links")
                            {
                                let scroll = popup.scroll_position_in_half_pages();
                                popup.contents_mut().switch_view(next, scroll);
                                popup.set_scroll_position_in_half_pages(0);
                            }
                        });
                    Ok(callback)
                });
            },
        )
        .register_fn_with_ctx(CTX, "restore-markdown-popup!", |ctx: &mut Context| {
            ctx.jobs.local_callback(async move {
                let callback: Box<super::LocalJobCallback> = Box::new(move |_, compositor, _| {
                    if let Some(popup) =
                        compositor.find_id::<ui::Popup<LinkedMarkdown>>("steel-markdown-links")
                    {
                        if let Some(scroll) = popup.contents_mut().restore_view() {
                            popup.set_scroll_position_in_half_pages(scroll);
                        }
                    }
                });
                Ok(callback)
            });
        })
        .register_fn("overlaid", |component: &mut WrappedDynComponent| {
            let inner: Option<Box<dyn Component + Send + Sync + 'static>> =
                component.inner.take().map(|x| {
                    Box::new(overlaid(BoxDynComponent::new(x)))
                        as Box<dyn Component + Send + Sync + 'static>
                });

            component.inner = inner;
        })
        .register_fn("Widget/list?", |value: SteelVal| {
            widgets::List::as_ref(&value).is_ok()
        })
        .register_fn("widget/list", |items: Vec<String>| {
            widgets::List::new(
                items
                    .into_iter()
                    .map(|x| ListItem::new(Text::from(x)))
                    .collect::<Vec<_>>(),
            )
        })
        .register_fn(
            "widget/list/render",
            |buf: &mut Buffer, area: Rect, list: widgets::List| list.render(area, buf),
        )
        .register_fn("block", || {
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::White))
                .border_type(BorderType::Rounded)
                .style(Style::default().bg(Color::Black))
        })
        .register_fn(
            "make-block",
            |style: Style, border_style: Style, borders: SteelString, border_type: SteelString| {
                let border_type = match border_type.as_str() {
                    "plain" => BorderType::Plain,
                    "rounded" => BorderType::Rounded,
                    "double" => BorderType::Double,
                    "thick" => BorderType::Thick,
                    _ => BorderType::Plain,
                };

                let borders = match borders.as_str() {
                    "top" => Borders::TOP,
                    "left" => Borders::LEFT,
                    "right" => Borders::RIGHT,
                    "bottom" => Borders::BOTTOM,
                    "all" => Borders::ALL,
                    _ => Borders::empty(),
                };

                Block::default()
                    .borders(borders)
                    .border_style(border_style)
                    .border_type(border_type)
                    .style(style)
            },
        )
        .register_fn(
            "block/render",
            |buf: &mut Buffer, area: Rect, block: Block| {
                block.render_with_bounds(area, buf);
            },
        )
        .register_fn("buffer/clear", |buffer: &mut Buffer, area: Rect| {
            for x in area.left()..area.right() {
                for y in area.top()..area.bottom() {
                    if let Some(cell) = buffer.get_mut(x, y) {
                        cell.reset()
                    };
                }
            }
        })
        .register_fn(
            "buffer/clear-with",
            |buffer: &mut Buffer, area: Rect, style: Style| {
                for x in area.left()..area.right() {
                    for y in area.top()..area.bottom() {
                        let cell = buffer.get_mut(x, y);
                        if let Some(cell) = cell {
                            cell.reset();
                            cell.set_style(style);
                        }
                    }
                }
            },
        )
        // Mutate a color in place, to save some headache.
        .register_fn(
            "set-color-rgb!",
            |color: &mut Color, r: u8, g: u8, b: u8| {
                *color = Color::Rgb(r, g, b);
            },
        )
        .register_fn("set-color-indexed!", |color: &mut Color, index: u8| {
            *color = Color::Indexed(index);
        })
        .register_fn("Color?", |color: SteelVal| Color::as_ref(&color).is_ok())
        .register_value("Color/Reset", Color::Reset.into_steelval().unwrap())
        .register_value("Color/Black", Color::Black.into_steelval().unwrap())
        .register_value("Color/Red", Color::Red.into_steelval().unwrap())
        .register_value("Color/White", Color::White.into_steelval().unwrap())
        .register_value("Color/Green", Color::Green.into_steelval().unwrap())
        .register_value("Color/Yellow", Color::Yellow.into_steelval().unwrap())
        .register_value("Color/Blue", Color::Blue.into_steelval().unwrap())
        .register_value("Color/Magenta", Color::Magenta.into_steelval().unwrap())
        .register_value("Color/Cyan", Color::Cyan.into_steelval().unwrap())
        .register_value("Color/Gray", Color::Gray.into_steelval().unwrap())
        .register_value("Color/LightRed", Color::LightRed.into_steelval().unwrap())
        .register_value(
            "Color/LightGreen",
            Color::LightGreen.into_steelval().unwrap(),
        )
        .register_value(
            "Color/LightYellow",
            Color::LightYellow.into_steelval().unwrap(),
        )
        .register_value("Color/LightBlue", Color::LightBlue.into_steelval().unwrap())
        .register_value(
            "Color/LightMagenta",
            Color::LightMagenta.into_steelval().unwrap(),
        )
        .register_value("Color/LightCyan", Color::LightCyan.into_steelval().unwrap())
        .register_value("Color/LightGray", Color::LightGray.into_steelval().unwrap())
        .register_fn("Color/rgb", Color::Rgb)
        .register_fn("Color-red", Color::red)
        .register_fn("Color-green", Color::green)
        .register_fn("Color-blue", Color::blue)
        .register_fn("Color/Indexed", Color::Indexed)
        .register_fn("set-style-fg!", |style: &mut Style, color: Color| {
            style.fg = Some(color);
        })
        .register_fn("style-fg", Style::fg)
        .register_fn("style-bg", Style::bg)
        .register_fn("style-with-italics", |style: &Style| {
            let patch = Style::default().add_modifier(Modifier::ITALIC);
            style.patch(patch)
        })
        .register_fn("style-with-bold", |style: Style| {
            let patch = Style::default().add_modifier(Modifier::BOLD);
            style.patch(patch)
        })
        .register_fn("style-with-dim", |style: &Style| {
            let patch = Style::default().add_modifier(Modifier::DIM);
            style.patch(patch)
        })
        .register_fn("style-with-slow-blink", |style: Style| {
            let patch = Style::default().add_modifier(Modifier::SLOW_BLINK);
            style.patch(patch)
        })
        .register_fn("style-with-rapid-blink", |style: Style| {
            let patch = Style::default().add_modifier(Modifier::RAPID_BLINK);
            style.patch(patch)
        })
        .register_fn("style-with-reversed", |style: Style| {
            let patch = Style::default().add_modifier(Modifier::REVERSED);
            style.patch(patch)
        })
        .register_fn("style-with-hidden", |style: Style| {
            let patch = Style::default().add_modifier(Modifier::HIDDEN);
            style.patch(patch)
        })
        .register_fn("style-with-crossed-out", |style: Style| {
            let patch = Style::default().add_modifier(Modifier::CROSSED_OUT);
            style.patch(patch)
        })
        .register_fn("style->fg", |style: &Style| style.fg)
        .register_fn("style->bg", |style: &Style| style.bg)
        .register_fn("set-style-bg!", |style: &mut Style, color: Color| {
            style.bg = Some(color);
        })
        .register_fn("style-underline-color", Style::underline_color)
        .register_fn("style-underline-style", Style::underline_style)
        .register_fn("UnderlineStyle?", |value: SteelVal| {
            UnderlineStyle::as_ref(&value).is_ok()
        })
        .register_value(
            "Underline/Reset",
            UnderlineStyle::Reset.into_steelval().unwrap(),
        )
        .register_value(
            "Underline/Line",
            UnderlineStyle::Line.into_steelval().unwrap(),
        )
        .register_value(
            "Underline/Curl",
            UnderlineStyle::Curl.into_steelval().unwrap(),
        )
        .register_value(
            "Underline/Dotted",
            UnderlineStyle::Dotted.into_steelval().unwrap(),
        )
        .register_value(
            "Underline/Dashed",
            UnderlineStyle::Dashed.into_steelval().unwrap(),
        )
        .register_value(
            "Underline/DoubleLine",
            UnderlineStyle::DoubleLine.into_steelval().unwrap(),
        )
        .register_value(
            "event-result/consume",
            SteelEventResult::Consumed.into_steelval().unwrap(),
        )
        .register_value(
            "event-result/consume-without-rerender",
            SteelEventResult::ConsumedWithoutRerender
                .into_steelval()
                .unwrap(),
        )
        .register_value(
            "event-result/ignore",
            SteelEventResult::Ignored.into_steelval().unwrap(),
        )
        .register_value(
            "event-result/ignore-and-close",
            SteelEventResult::IgnoreAndClose.into_steelval().unwrap(),
        )
        .register_value(
            "event-result/close",
            SteelEventResult::Close.into_steelval().unwrap(),
        )
        .register_fn("style", Style::default)
        .register_fn("Event?", |value: SteelVal| Event::as_ref(&value).is_ok())
        .register_fn("focus-gained-event?", |event: Event| {
            matches!(event, Event::FocusGained)
        })
        .register_fn("focus-lost-event?", |event: Event| {
            matches!(event, Event::FocusLost)
        })
        .register_fn("paste-event?", |event: Event| {
            matches!(event, Event::Paste(_))
        })
        .register_fn("paste-event-string", |event: Event| {
            if let Event::Paste(p) = event {
                Some(p)
            } else {
                None
            }
        })
        .register_fn("key-event?", |event: Event| matches!(event, Event::Key(_)))
        .register_fn("string->key-event", |value: SteelString| {
            KeyEvent::from_str(value.as_str())
        })
        .register_fn("event->key-event", |event: Event| {
            if let Event::Key(k) = event {
                Some(k)
            } else {
                None
            }
        })
        .register_fn("key-event-char", |event: Event| {
            if let Event::Key(event) = event {
                event.char()
            } else {
                None
            }
        })
        .register_fn("on-key-event-char", |event: KeyEvent| event.char())
        .register_fn("key-event-modifier", |event: Event| {
            if let Event::Key(KeyEvent { modifiers, .. }) = event {
                Some(modifiers.bits())
            } else {
                None
            }
        })
        .register_value(
            "key-modifier-ctrl",
            SteelVal::IntV(KeyModifiers::CONTROL.bits() as isize),
        )
        .register_value(
            "key-modifier-shift",
            SteelVal::IntV(KeyModifiers::SHIFT.bits() as isize),
        )
        .register_value(
            "key-modifier-alt",
            SteelVal::IntV(KeyModifiers::ALT.bits() as isize),
        )
        .register_value(
            "key-modifier-super",
            SteelVal::IntV(KeyModifiers::SUPER.bits() as isize),
        )
        .register_fn("key-event-F?", |event: Event, number: u8| match event {
            Event::Key(KeyEvent {
                code: KeyCode::F(x),
                ..
            }) => number == x,
            _ => false,
        })
        .register_fn("mouse-event?", |event: Event| {
            matches!(event, Event::Mouse(_))
        })
        .register_fn("event-mouse-kind", |event: Event| {
            if let Event::Mouse(MouseEvent { kind, .. }) = event {
                match kind {
                    helix_view::input::MouseEventKind::Down(MouseButton::Left) => 0,
                    helix_view::input::MouseEventKind::Down(MouseButton::Right) => 1,
                    helix_view::input::MouseEventKind::Down(MouseButton::Middle) => 2,
                    helix_view::input::MouseEventKind::Up(MouseButton::Left) => 3,
                    helix_view::input::MouseEventKind::Up(MouseButton::Right) => 4,
                    helix_view::input::MouseEventKind::Up(MouseButton::Middle) => 5,
                    helix_view::input::MouseEventKind::Drag(MouseButton::Left) => 6,
                    helix_view::input::MouseEventKind::Drag(MouseButton::Right) => 7,
                    helix_view::input::MouseEventKind::Drag(MouseButton::Middle) => 8,
                    helix_view::input::MouseEventKind::Moved => 9,
                    helix_view::input::MouseEventKind::ScrollDown => 10,
                    helix_view::input::MouseEventKind::ScrollUp => 11,
                    helix_view::input::MouseEventKind::ScrollLeft => 12,
                    helix_view::input::MouseEventKind::ScrollRight => 13,
                }
                .into_steelval()
            } else {
                false.into_steelval()
            }
        })
        .register_fn("event-mouse-row", |event: Event| {
            if let Event::Mouse(MouseEvent { row, .. }) = event {
                row.into_steelval()
            } else {
                false.into_steelval()
            }
        })
        .register_fn("event-mouse-col", |event: Event| {
            if let Event::Mouse(MouseEvent { column, .. }) = event {
                column.into_steelval()
            } else {
                false.into_steelval()
            }
        })
        // Is this mouse event within the area provided
        .register_fn("mouse-event-within-area?", |event: Event, area: Rect| {
            if let Event::Mouse(MouseEvent { row, column, .. }) = event {
                column > area.x
                    && column < area.x + area.width
                    && row > area.y
                    && row < area.y + area.height
            } else {
                false
            }
        });

    macro_rules! register {
        ($name:expr, $function:expr, $doc:expr) => {
            module.register_fn($name, $function);
            {
                let doc = format_docstring($doc);
                builtin_components_module.push_str(&format!(
                    r#"
(provide {})
;;@doc
{}
(define {} helix.components.{})
                    "#,
                    $name, doc, $name, $name
                ));
            }
        };
    }

    macro_rules! register_key_events {
        ($ ( $name:expr => $key:tt ) , *, ) => {
            $(
              register!(concat!("key-event-", $name, "?"), |event: Event| {
                  matches!(
                      event,
                      Event::Key(
                          KeyEvent {
                              code: KeyCode::$key,
                              ..
                          }
                      ))
                  },
                &format!(r#"
Check whether the given event is the key: {}

```scheme
(key-event-{}? event)
```
event: Event?"#, $name, $name));
            )*
        };
    }

    // Key events for individual key codes
    register_key_events!(
        "escape" => Esc,
        "backspace" => Backspace,
        "enter" => Enter,
        "left" => Left,
        "right" => Right,
        "up" => Up,
        "down" => Down,
        "home" => Home,
        "end" => End,
        "page-up" => PageUp,
        "page-down" => PageDown,
        "tab" => Tab,
        "delete" => Delete,
        "insert" => Insert,
        "null" => Null,
        "caps-lock" => CapsLock,
        "scroll-lock" => ScrollLock,
        "num-lock" => NumLock,
        "print-screen" => PrintScreen,
        "pause" => Pause,
        "menu" => Menu,
        "keypad-begin" => KeypadBegin,
    );

    if generate_sources {
        generate_module("components.scm", &builtin_components_module);
        configure_lsp_builtins("component", &module);
    }

    (module, builtin_components_module)
}

fn buffer_set_string(
    buffer: &mut tui::buffer::Buffer,
    x: u16,
    y: u16,
    string: SteelVal,
    style: Style,
) -> steel::rvals::Result<()> {
    match string {
        SteelVal::StringV(string) => {
            buffer.set_string(x, y, string.as_str(), style);
            Ok(())
        }
        SteelVal::Custom(c) => {
            if let Some(string) =
                as_underlying_type::<steel::steel_vm::ffi::MutableString>(c.read().as_ref())
            {
                buffer.set_string(x, y, string.string.as_str(), style);
                Ok(())
            } else {
                steel::stop!(TypeMismatch => "buffer-set-string! expected a string")
            }
        }
        _ => {
            steel::stop!(TypeMismatch => "buffer-set-string! expected a string")
        }
    }
}

/// A dynamic component, used for rendering
pub struct SteelDynamicComponent {
    name: SteelString,
    // This _should_ be a struct, but in theory can be whatever you want. It will be the first argument
    // passed to the functions in the remainder of the struct.
    state: SteelVal,
    handle_event: Option<SteelVal>,
    _should_update: Option<SteelVal>,
    render: SteelVal,
    cursor: Option<SteelVal>,
    required_size: Option<SteelVal>,

    // Cached key event; we keep this around so that when sending
    // events to the event handler, we can reuse the heap allocation
    // instead of re-allocating for every event (which might be a lot)
    key_event: Option<SteelVal>,

    // Just root all of the inputs so that we don't have any issues with
    // things dropping
    _roots: Vec<RootedSteelVal>,

    generation: usize,
}

impl SteelDynamicComponent {
    pub fn new(
        name: SteelString,
        state: SteelVal,
        render: SteelVal,
        h: HashMap<String, SteelVal>,
    ) -> Self {
        let mut roots = vec![state.clone().as_rooted(), render.clone().as_rooted()];

        for value in h.values() {
            roots.push(value.clone().as_rooted());
        }

        Self {
            name,
            state,
            render,
            handle_event: h.get("handle_event").cloned(),
            _should_update: h.get("should_update").cloned(),
            cursor: h.get("cursor").cloned(),
            required_size: h.get("required_size").cloned(),
            key_event: None,
            _roots: roots,
            generation: load_generation(),
        }
    }

    pub fn new_dyn(
        name: SteelString,
        state: SteelVal,
        render: SteelVal,
        h: HashMap<String, SteelVal>,
    ) -> WrappedDynComponent {
        let s = Self::new(name, state, render, h);

        WrappedDynComponent {
            inner: Some(Box::new(s)),
        }
    }
}

impl Custom for SteelDynamicComponent {}

impl Custom for Box<dyn Component> {}

#[derive(Clone)]
enum SteelEventResult {
    Consumed,
    Ignored,
    IgnoreAndClose,
    Close,
    ConsumedWithoutRerender,
}

impl Custom for SteelEventResult {}

impl Component for SteelDynamicComponent {
    fn name(&self) -> Option<&str> {
        Some(&self.name)
    }

    fn render(
        &mut self,
        area: helix_view::graphics::Rect,
        frame: &mut tui::buffer::Buffer,
        ctx: &mut compositor::Context,
    ) {
        if !is_current_generation(self.generation) {
            return;
        }

        // Skip rendering if the function is actually false
        if let SteelVal::BoolV(false) = self.render {
            return;
        }

        let mut ctx = with_context_guard(ctx);

        // Pass the `state` object through - this can be used for storing the state of whatever
        // plugin thing we're attempting to render
        let thunk = |engine: &mut Engine, f| {
            engine.call_function_with_args_from_mut_slice(
                self.render.clone(),
                &mut [self.state.clone(), area.into_steelval().unwrap(), f],
            )
        };

        enter_engine(|guard| {
            if let Err(e) = guard
                .with_mut_reference::<tui::buffer::Buffer, tui::buffer::Buffer>(frame)
                .with_mut_reference::<Context, Context>(&mut ctx)
                .consume(|engine, args| {
                    let mut arg_iter = args.into_iter();

                    let buffer = arg_iter.next().unwrap();
                    let context = arg_iter.next().unwrap();

                    engine.update_value(CTX, context);

                    (thunk)(engine, buffer)
                })
            {
                let name = self.name.clone();
                super::present_error_inside_engine_context_with_callback(
                    &mut ctx,
                    guard,
                    e,
                    move |compositor| {
                        compositor.remove_by_dynamic_name(&name);
                    },
                );
            }
        });
    }

    fn handle_event(
        &mut self,
        event: &Event,
        ctx: &mut compositor::Context,
    ) -> compositor::EventResult {
        // Ignore this event off the stack
        if !is_current_generation(self.generation) {
            let name = self.name.clone();

            return compositor::EventResult::Ignored(Some(Box::new(
                move |compositor: &mut compositor::Compositor, _| {
                    compositor.remove_by_dynamic_name(&name);
                },
            )));
        }

        if let Some(handle_event) = &mut self.handle_event {
            let mut ctx = with_context_guard(ctx);

            match self.key_event.as_mut() {
                Some(SteelVal::Custom(key_event)) => {
                    // Save the headache, reuse the allocation
                    if let Some(inner) =
                        steel::rvals::as_underlying_type_mut::<Event>(key_event.write().as_mut())
                    {
                        *inner = event.clone();
                    }
                }

                None => {
                    self.key_event = Some(event.clone().into_steelval().unwrap());
                }
                _ => {
                    panic!("This event needs to stay as a steelval");
                }
            }

            // Pass the `state` object through - this can be used for storing the state of whatever plugin thing we're
            // attempting to render
            let thunk = |engine: &mut Engine| {
                engine.call_function_with_args_from_mut_slice(
                    handle_event.clone(),
                    &mut [self.state.clone(), self.key_event.clone().unwrap()],
                )
            };

            let res = match enter_engine(|guard| {
                guard
                    .with_mut_reference::<Context, Context>(&mut ctx)
                    .consume_once(move |engine, arguments| {
                        let context = arguments.into_iter().next().unwrap();
                        engine.update_value(CTX, context);
                        thunk(engine)
                    })
            }) {
                Ok(v) => {
                    let value = SteelEventResult::from_steelval(&v);

                    match value {
                        Ok(SteelEventResult::Close) => {
                            let name = self.name.clone();

                            compositor::EventResult::Consumed(Some(Box::new(
                                move |compositor: &mut compositor::Compositor, _| {
                                    // remove the layer
                                    compositor.remove_by_dynamic_name(&name);
                                },
                            )))
                        }
                        Ok(SteelEventResult::Consumed) => compositor::EventResult::Consumed(None),
                        Ok(SteelEventResult::ConsumedWithoutRerender) => {
                            compositor::EventResult::ConsumedWithoutRerender
                        }
                        Ok(SteelEventResult::Ignored) => compositor::EventResult::Ignored(None),
                        Ok(SteelEventResult::IgnoreAndClose) => {
                            let name = self.name.clone();

                            compositor::EventResult::Ignored(Some(Box::new(
                                move |compositor: &mut compositor::Compositor, _| {
                                    // remove the layer
                                    compositor.remove_by_dynamic_name(&name);
                                },
                            )))
                        }
                        _ => compositor::EventResult::Ignored(None),
                    }
                }
                Err(e) => {
                    // Present the error
                    enter_engine(|x| present_error_inside_engine_context(&mut ctx, x, e));

                    compositor::EventResult::Ignored(None)
                }
            };

            res
        } else {
            compositor::EventResult::Ignored(None)
        }
    }

    fn should_update(&self) -> bool {
        if !is_current_generation(self.generation) {
            return true;
        }

        if let Some(should_update) = &self._should_update {
            let thunk = |engine: &mut Engine| {
                engine.call_function_with_args_from_mut_slice(
                    should_update.clone(),
                    &mut [self.state.clone()],
                )
            };

            match enter_engine(thunk) {
                // Only an explicit #f skips the render; anything else (including
                // an erroring hook) renders, to stay safe.
                Ok(v) => !matches!(v, SteelVal::BoolV(false)),
                Err(_) => true,
            }
        } else {
            true
        }
    }

    fn cursor(
        &self,
        area: helix_view::graphics::Rect,
        _ctx: &Editor,
    ) -> (
        Option<helix_core::Position>,
        helix_view::graphics::CursorKind,
    ) {
        if !is_current_generation(self.generation) {
            return (None, helix_view::graphics::CursorKind::Hidden);
        }

        if let Some(cursor) = &self.cursor {
            // Pass the `state` object through - this can be used for storing the state of whatever plugin thing we're
            // attempting to render
            let thunk = |engine: &mut Engine| {
                engine.call_function_with_args_from_mut_slice(
                    cursor.clone(),
                    &mut [self.state.clone(), area.into_steelval().unwrap()],
                )
            };

            let cursor_call_result = enter_engine(thunk);

            match cursor_call_result {
                Ok(c) => match c {
                    // Specify the style of the list
                    SteelVal::ListV(generic_list) => {
                        if generic_list.len() != 2 {
                            log::info!("Error: Unable to destructure list of length: {} while setting the cursor position", generic_list.len());
                            (None, CursorKind::Block)
                        } else {
                            let maybe_position = Option::<helix_core::Position>::from_steelval(
                                generic_list.get(0).unwrap(),
                            );

                            let cursor_kind = match generic_list.get(1) {
                                Some(SteelVal::SymbolV(s) | SteelVal::StringV(s)) => {
                                    match s.as_str() {
                                        "block" => CursorKind::Block,
                                        "hidden" => CursorKind::Hidden,
                                        "bar" => CursorKind::Bar,
                                        "underline" => CursorKind::Underline,
                                        _ => CursorKind::Block,
                                    }
                                }

                                _ => CursorKind::Block,
                            };

                            match maybe_position {
                                Ok(v) => (v, cursor_kind),
                                Err(e) => {
                                    log::info!("Error: {:?}", e);
                                    (None, cursor_kind)
                                }
                            }
                        }
                    }
                    other => {
                        let result = Option::<helix_core::Position>::from_steelval(&other);
                        match result {
                            Ok(v) => (v, CursorKind::Block),
                            // TODO: Figure out how to pop up an error message
                            Err(_e) => {
                                log::info!("Error: {:?}", _e);
                                (None, CursorKind::Block)
                            }
                        }
                    }
                },
                Err(e) => {
                    log::info!("Error: {:?}", e);
                    (None, CursorKind::Block)
                }
            }
        } else {
            (None, helix_view::graphics::CursorKind::Hidden)
        }
    }

    fn required_size(&mut self, viewport: (u16, u16)) -> Option<(u16, u16)> {
        if !is_current_generation(self.generation) {
            return None;
        }

        if let Some(required_size) = &mut self.required_size {
            enter_engine(|x| {
                x.call_function_with_args_from_mut_slice(
                    required_size.clone(),
                    &mut [self.state.clone(), viewport.into_steelval().unwrap()],
                )
            })
            .and_then(|x| Option::<(u16, u16)>::from_steelval(&x))
            .ok()
            .flatten()
        } else {
            None
        }
    }

    fn type_name(&self) -> &'static str {
        std::any::type_name::<Self>()
    }

    fn id(&self) -> Option<&'static str> {
        None
    }
}
