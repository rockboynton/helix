# GitLens-style blame

### Try it

Load the [GitLens modules](https://github.com/rockboynton/helix/tree/neohelix/runtime/plugins/gitlens/) through your Steel configuration
as described below. Importing the plugin does not install keybindings.

1. Launch this build with `hx path/to/file`.
2. Trust the repository with `:workspace-trust`.
3. Put the cursor on a committed line and use your configured shortcut:
   **Space B** in the author's keymap, or **B** in the minimal example below.
4. Use **Tab** to select a link, **Enter** to open it, or **d** to inspect the commit diff.
5. Press **d** again to return to blame details, or **Esc** to close the popup.

The example `B` binding overrides Helix's default backward-WORD motion. Without
a user override, `Space B` invokes native statusline blame instead. The popup is independent
of inline blame; it does not require enabling it.

### Installation and configuration

Neohelix packages GitLens under `runtime/plugins/gitlens/`. Steel searches the
runtime automatically, so no copy or symlink in your user config is needed.
It is optional: your configuration must import it and install its shortcut.
For a separate installation, copy or symlink that directory into
`~/.config/helix/plugins/gitlens/`, keeping both Scheme files together. These
modules require Neohelix's native Steel bindings; they are not standalone plugins
for an unmodified upstream build. Your own configuration stays outside this repo.

In your user `helix.scm`, import and export the commands:

```scheme
(require "plugins/gitlens/gitlens.scm")
(provide gitlens-blame gitlens-clear-cache)
```

In your separate keybindings module, add `"B" ":gitlens-blame"` to the normal-mode
keymap. A minimal standalone binding installer would be:

```scheme
(require "helix/keymaps.scm")
(provide configure-keybindings!)

(define (configure-keybindings!)
  (add-global-keybinding
    (hash "normal" (hash "B" ":gitlens-blame"))))
```

Call that installer from your user startup configuration. Your existing full
keybindings module can keep the binding alongside all your other shortcuts.
The plugin retains popup-local controls such as `d` and `y`.

Steel startup runs user configuration first, then a trusted project's
`.helix/helix.scm` and `.helix/init.scm` when both exist. Each layer resolves its
own relative imports; a project does not need to import the user's absolute path.
`HELIX_STEEL_CONFIG`, when set, selects the user layer rather than bypassing
project trust. Missing TOML files use built-in defaults. `--health` includes user
and trusted-project Steel overrides without starting the terminal UI or language servers.

### What the popup shows

- The current line's commit author in a compact header.
- A human-readable authored date and time, including the original timezone
  (for example, `Oct 11, 2026 at 01:49 (UTC-07:00)`).
- The commit title and commit-message body, with an abbreviated SHA in the action row.
  Press **y** for the full SHA.
- Associated GitHub PR numbers, titles, and open/closed/merged status.
- Selectable commit and PR links, with the commit selected initially when available.
- Immediate PR hints from recognizable `Title (#123)` or merge-commit messages.
  These are explicitly unverified until GitHub confirms the association.
- Original upstream PR hints from `Source:` provenance in ported commits.
  `Source:` is part of the commit message, not an extra metadata service.

The author/date header sits above the commit message. A separate action row below
the message shows the commit and PR links, with the selected link in brackets,
plus **d diff** and **y hash**. Without a commit link, the short SHA labels the
**y** action instead. With many PRs, the footer shows up to three links around
the current selection; **Tab** still cycles through every link.
Full URLs do not take up popup space; **c** copies
the selected URL. The action row stays visible while long content scrolls and
wraps in narrow panes. There is no line-number section or Commit/Diff tab bar.
Height fits the content, up to 72 columns wide. Near the bottom of the screen,
the popup prefers to expand upward when that offers more room.

### Controls

| Key / command | Action |
| --- | --- |
| `B` in normal mode | Open blame details for the current line |
| `Tab` / `Shift-Tab` | Select the next / previous commit or PR link |
| `Enter` | Open the selected link in your default browser |
| `c` | Copy the selected link |
| `y` | Copy the full commit hash, including from the diff view |
| `d` | Open the full commit diff; press again to return to blame details |
| `Ctrl-d` / `Ctrl-u`, `Page Down` / `Page Up` | Scroll the popup |
| `Esc` | Dismiss the popup |
| `:gitlens-blame` | Open the popup without using the keybinding |
| `:gitlens-clear-cache` | Clear saved PR metadata |

Both copy actions write Helix's default yank register and the system clipboard.
If the clipboard is unavailable, the value remains available for `p`. Links are
keyboard-actionable, not mouse-click/OSC-8 terminal hyperlinks; only HTTPS links
can be opened.

### Commit diff

**d** opens the full local commit patch in a syntax-highlighted diff block,
independent of GitHub. This is a unified Git patch, not a Delta-style side-by-side
or word-level diff renderer.

Press **d** again, even while loading, to restore the original GitLens popup's
selected link and scroll position without repeating the PR lookup. PR enrichment
can finish in the background while the diff is open and appears on return.

The patch is loaded through asynchronous `git show`, with a five-second timeout
and a 1 MiB output limit. External diff commands and textconv are disabled.
Oversized patches display an explicit error. Merge commits compare against their
first parent; binary changes use Git's summary.

### Performance and caching

Local metadata is native and loaded in a background worker. GitHub enrichment uses
native Octocrab HTTP with your existing GitHub authentication, a five-second timeout, no shell
interpolation, bounded output, and a five-minute/128-entry persistent cache. Only
Shift-B initiates a plugin lookup; no plugin network work runs on startup or render.
Saved metadata survives editor restarts; stale details remain visible while
refreshing, for up to seven days. The cache is lazy-loaded on the first request,
stored in Helix's cache directory under `plugins/gitlens-pr-v1.json` (normally
`$XDG_CACHE_HOME/helix/plugins/gitlens-pr-v1.json`, or
`~/.cache/helix/plugins/gitlens-pr-v1.json` on Linux), and contains metadata only,
never authentication tokens. Unix files are mode `0600`; private repository titles
may be present. Run `:gitlens-clear-cache` to discard saved details.
The existing `inline-blame.auto-fetch` setting is independent of this plugin.
Enrichment preserves selection and scroll position. Replies for changed
documents/versions/cursor lines are ignored, and late replies cannot reopen
dismissed popups or replace a diff view you have already left.

### Forks and upstream PR links

Origin is preferred for actual commit lookups and commit links. Upstream provides
original commit-message PR hints in forks. Up to 20 associated PRs are displayed
using the [commit-to-PR API](https://docs.github.com/en/rest/commits/commits#list-pull-requests-associated-with-a-commit).

Ported commits with `Source:` provenance use the fork for commit association
checks and retain the upstream PR as a separate unverified message hint.
Verified PR links retain GitHub's canonical repository, which can differ from
the commit lookup repository. Bare message references remain unverified hints.
Older cache records with rewritten links are invalidated automatically.
Confirmed unpublished commits omit the dead commit link; publishing the branch
makes that hash available on GitHub.

### Toggleable full-file annotations

`:blame-toggle` toggles a GitLens-style strip to the left of the focused view's
source text: abbreviated commit, commit date and author for each real source
line. It reserves actual gutter width and scrolls with the file, including when
soft wrapping is enabled. Continuation rows stay blank. The strip hides on panes
narrower than 60 columns and otherwise uses up to 38 columns (at most one third
of the pane). The file-tree sidebar remains independent.

This is a native core command, not the Steel popup plugin. It reuses the full-file
blame worker/cache; no repository or network requests are started by rendering.
It requires a saved path and workspace trust. Inserted/uncommitted lines are
marked `Uncommitted`. Toggle on again to request a fresh snapshot; reloaded files
also refresh visible annotations. The base theme scope is `ui.virtual.blame`
with `ui.virtual.inline-blame` as fallback. Individual fields use
`ui.virtual.blame.commit`, `.date`, `.author`, and `.uncommitted`; if absent,
they use your theme's `constant`, `comment`, `variable.parameter`, and `warning`
colors respectively. This applies in both Git and colocated JJ repositories.
No shortcut is installed by importing
the plugin; bind `:blame-toggle` in your keymap (the author's config uses `' g b`).
The existing on-demand popup shortcut remains separate.

### Requirements and limitations

Blame resolves directory aliases on both the file path and Git worktree root
before computing the repository-relative path. This supports symlinked checkout
paths and linked worktrees, including macOS-style temporary-directory aliases.
Older builds could report only `prefix not found` for this mismatch; remaining
outside-worktree errors now identify the two paths. This happens before GitHub
authentication or API lookup.

- The repository must be trusted. Uncommitted lines have no historical blame.
- GitHub enrichment uses a pooled native Octocrab client—no `gh` subprocess is
  needed for requests or credential lookup. Offline/authentication failures and
  non-GitHub repositories still show local commit metadata.
- GitHub.com and GitHub Enterprise hosts are derived from repository remotes;
  no hostname configuration is needed. HTTPS, `git@host:owner/repo.git`, and
  `ssh://git@host/owner/repo.git` forms are supported. Lookups use
  the host's native HTTPS API and that host's existing authentication.
  Public and Enterprise PR caches are isolated by hostname. Canonical PR URLs
  may point to another repository on the same host, but never another host.
  A Git remote alone cannot identify its forge; non-GitHub hosts fall back to
  local details when the GitHub API lookup fails. SSH aliases must resolve to
  the actual web/API hostname in the remote; ports and credential-bearing URLs
  are not currently supported.
- Authentication follows the GitHub CLI's token precedence: `GH_TOKEN` then
  `GITHUB_TOKEN` for GitHub.com/Enterprise Cloud; `GH_ENTERPRISE_TOKEN` then
  `GITHUB_ENTERPRISE_TOKEN` for Enterprise Server. Otherwise the client reads
  the selected host/account from `hosts.yml` and its native credential store
  (Linux Secret Service, macOS Keychain, Windows Credential Manager). No tokens
  enter Steel, popups, logs, or the PR cache. `GH_CONFIG_DIR`/`XDG_CONFIG_HOME`
  are respected. You can still use `gh auth login` to set up a saved login.
  A nonempty environment token bypasses credential-store access entirely; use
  `GH_ENTERPRISE_TOKEN` for custom Enterprise hosts when Keychain access by `hx`
  is unavailable. Inject it with your approved secret tooling into the process
  that launches Helix, not into version-controlled Nix or Steel configuration.
  Restart Helix after setting it. SSH keys authenticate Git transport, not PR
  API requests. No `gh` credential-helper subprocess is used.

  For a one-session token supplied manually, Bash and Zsh can prompt without
  echoing it or putting the token itself in shell history:

  ```sh
  printf 'Enterprise token: '
  read -r -s neohelix_token
  printf '\n'
  GH_ENTERPRISE_TOKEN="$neohelix_token" hx
  unset neohelix_token
  ```

- HTTP clients are reused for up to eight hosts. After changing credentials,
  run `gitlens-clear-cache` or restart Helix to rebuild clients. Requests have a
  five-second total deadline and a 1 MiB response limit; redirects and retries
  are disabled. System TLS roots are used; certificate verification stays on.
- The full commit patch requires the `git` executable and local commit history.
- This is line/commit inspection, not the entire VS Code GitLens feature set:
  there is no file-history browser or general issue-reference resolver.

### Creating a token without Keychain

Create the token on the **same GitHub host as the repository**: sign in to your
company's Enterprise instance for company repositories, not github.com.

1. Open **Settings → Developer settings → Personal access tokens → Fine-grained
   tokens → Generate new token**.
2. Name it `Neohelix`, choose an expiration, and select the organization/resource
   owner and only the repositories you need.
3. Under repository permissions, grant **Pull requests: Read-only**. That is the
   permission required by GitLens's commit-to-PR endpoint; write/admin permissions
   are not needed. Repository contents and blame are read from your local clone.
4. Generate the token and complete any required organization approval before
   accessing private repositories. Treat the token as a password.
5. Supply it to a fresh Helix process using the prompt above:
   `GH_ENTERPRISE_TOKEN` for custom Enterprise hosts, or `GH_TOKEN` for github.com
   and `*.ghe.com`. A nonempty environment token bypasses Keychain entirely.

GitHub's authoritative instructions cover
[creating a fine-grained token](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens#creating-a-fine-grained-personal-access-token)
and the
[commit-to-PR endpoint's required permissions](https://docs.github.com/en/rest/commits/commits#list-pull-requests-associated-with-a-commit).
For Enterprise Server, select your server's version in GitHub Docs; token options
depend on the installed version and company policy. If fine-grained tokens are
unavailable or blocked, follow your administrator's approved authentication
process rather than granting broad classic-token scopes as a workaround.
Never put the token in committed Nix/Steel configuration, logs, or issue reports.
After replacing or rotating it, restart Helix or run `:gitlens-clear-cache`.

### Implementation and disabling

The core Steel bindings provide asynchronous native metadata, generic bounded
process execution, native Octocrab HTTP/authentication, private JSON cache
storage, and a linked Markdown popup. Remote selection, cache policy,
formatting, and popup-local controls live in the plugin module. The global `B`
binding lives in `keybindings.scm`; importing GitLens does not install keybindings.
To disable the shortcut, remove or remap `"B" ":gitlens-blame"` in that keymap.
To remove the plugin entirely, also remove its import and command re-exports from
`helix.scm`.

The PR cache holds 128 repository–commit pairs total, not 128 lines. Lines
sharing a commit share an entry. Adding a 129th distinct commit evicts the
oldest-fetched entry; reading an entry does not update its timestamp. Revisiting
an evicted commit shows local blame first and fetches PR metadata again. A rebase
that changes the blamed commit hash uses a new cache key on the next request.
