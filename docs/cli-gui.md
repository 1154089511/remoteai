# Agent Hub conversations with Codex, Claude and Gemini

The CLI selector changes who answers the next message in the open conversation. Use the composer footer on
desktop or the CLI row below the account in mobile chat settings. Choosing an engine keeps the current editor,
draft, attachments, quotes, project, visible history and original sidebar entry. It does not start a session or
send conversation data. Sending the next message creates a backing session only if that CLI has not participated
before. Switching back resumes its existing session. A new conversation starts a separate history.

Each host uses its existing Codex messages, composer, model picker, project controls, history navigation,
file change views and queue. Claude and Gemini supply their own models, permission modes, tool results,
approvals, questions and installation actions. The selector displays the installed CLI version on the selected
computer. Codex's service status stays beside its selector. If a provider does not report usage, its metrics
are shown as unavailable. Archived conversations are read-only.

## Switching and history

- Complete or stop a running turn, resolve any pending approval, and clear pending messages before switching.
  This keeps replies, permissions and follow-ups on their intended provider. A host without the
  `threadSwitchV1` capability retains its original engine for existing conversations.
- A visible conversation has one original entry. The host records the provider IDs and boundaries between
  turns in `thread-links-v1.json` inside the private CLI runtime. It checks the previous revision before
  adding a switch. Entries from other native CLI or Paseo sessions are never imported.
- Codex turns retain their IDs. Claude and Gemini turns are positioned by user-message ordinal because
  native replay can change event sequence numbers. Each provider keeps its own history cursor and tool IDs.
  The running list and sidebar navigate to the original conversation even when a different CLI is replying.
- On a handoff, the destination receives the public turns it missed since its last contribution. The context
  uses the existing hidden conversation envelope. It includes user text, final replies, plans and paths of
  completed edits. It omits private reasoning, raw tool output, approval details, other hidden context and
  attachment bytes. It uses the loaded history, starting with the most recent messages, up to 48 messages,
  6,000 characters per message and 30,000 characters for the serialized envelope. Omitted history is marked
  as truncated. Reattach a file or image when the destination needs its original contents.
- File and folder mentions use paths on the selected computer. With `fileAttachmentsV1`, uploaded files
  follow the same host transfer limits and attachment directory as Codex. Skill documents can be referenced
  as files. With `conversationReferencesV1`, the host retrieves recent public messages of explicitly
  selected Codex conversations without resuming them. The transcript retains the reference label.
  Provider-specific references that cannot be represented are rejected with the draft intact.
- On hosts with `queueV1`, follow-ups to Claude and Gemini normally wait on the computer for an idle session.
  They can be reordered, edited or removed. The worker stores a claim before dispatch and pauses after a
  failed delivery, stop or worker restart. Check the transcript before explicitly resuming a paused queue.

## Claude questions and live instructions

In an existing Claude conversation, use the question bubble next to the composer or choose the side
question in the mobile **+** menu. You can also type `/btw` followed by a question. The question uses
the active conversation's account and context. Closing the panel keeps its current answer until you
switch conversations. Text-only questions run independently of the main turn, approvals and queue.
They use a separate model request and may count towards the account's usage.

On a host advertising `sideQuestionV1`, the worker forks the native Claude session with tools and
persistence disabled. If the first turn has no native session ID yet, it supplies recent visible
messages to a temporary CLI process. The worker resolves the account and session on the host.

On a host advertising `steerV1`, select **Move direction** on a queued message to send it into
Claude's running turn. Turning off message queueing sends new instructions directly while Claude is
working. Each request names the expected turn. If that turn ends or the provider cannot accept the
instruction, the draft stays available for review. The worker uses `steerAgentRun` to avoid the SDK's
interrupt-and-replace fallback. Approval requests still need a response. Older hosts retain their
existing queue behavior.

## Setup

Choose the account or third-party provider in the existing GUI account picker, select a CLI in the desktop composer
footer or mobile chat settings, then click Install. The application installs the vendor's official npm package
and verifies its executable version. It also prepares the private conversation runtime and npm automatically. Existing
system installations remain usable. The installation links open the official guides.

- Claude Code: https://code.claude.com/docs/en/setup#install-claude-code
- Gemini CLI: https://geminicli.com/docs/get-started/installation/

The install/update button performs installation. The adjacent external-link icon opens the vendor guide.
Packages come from registry.npmjs.org in an application-owned directory. The npm bootstrap archive is checked
against its published SHA-512 integrity before safe extraction. Windows uses the app's bundled Node runtime.
Other systems need Node.js 22 or newer. Version discovery prefers the managed installation, then PATH.

Installation includes the exact `@getpaseo/server@0.15.4` release in the application's data
directory. Its configuration, conversation state and logs are isolated from the user's Paseo home. A private
loopback daemon with a random password runs inside the Node worker; public relay, web UI, MCP injection and
Paseo plugins and speech features are disabled. CLI homes are private. The account bridge does not require
separate Anthropic or Google login sessions. Existing CLI authentication files are not modified.

## Accounts and models

Claude can use a [native Claude Code account](claude-code-accounts.md). Startup discovery adds the local
login to the account list without changing the default. Selecting it binds new Claude conversations
to the corresponding isolated profile. Existing conversations keep their original route and model.

By default, both engines use the GUI account selection, including internal accounts, third-party providers and
aggregate providers. The GUI account catalog supplies the model and reasoning options. Switching accounts
invalidates the catalog. Each message validates the selected model before execution.

For GUI account routes, the worker gives each CLI a private loopback endpoint and credential. Actual account credentials stay in
Rust. Claude Messages and Gemini GenerateContent requests enter the existing GUI Responses forwarding path,
which retains account switching, quota handling, provider protocol conversion and token-usage capture.
The CLI's native model alias does not choose the upstream model. A persisted conversation route stores the
actual selected model and reasoning setting, and survives worker restarts.

## Run a new Claude conversation on an SSH host

In the desktop composer, choose **Run on** before sending the first message. **This computer** keeps the
existing local behavior. Selecting a saved SSH profile starts the new Claude process on that host and keeps
the selected project on this computer. Existing conversations keep the execution location they were created
with; changing the picker only affects a new conversation.

The desktop opens an authenticated SSH connection using the saved host fingerprint. It starts a loopback-only
WebDAV server for the selected local project, then requests reverse SSH forwards for that project, the local
account bridge and the local Chrome MCP helper. The Ubuntu host mounts the project with `davfs2` and runs
Claude Code from that mount. File reads and writes go through that mount to the selected project on this
computer. The local Paseo daemon keeps the local project path in session metadata and the SSH launcher
changes to the VM mount path before starting Claude. Browser tools go through this computer's Remote AI Chrome MCP helper. The Claude account route
stays behind the local account bridge; the VM receives only its short-lived local proxy credential.

The SSH host needs Python 3, `davfs2`, FUSE access, a `claude` executable on the login shell's `PATH`, and
permission to mount and unmount a temporary `davfs2` workspace without an interactive prompt. For a
non-root SSH user, this usually means administrator-approved non-interactive `sudo` access to `mount`,
`umount` and `chown` for the temporary credentials file. Its SSH server must permit remote TCP forwarding
to loopback. The saved SSH host must already be
trusted in Remote AI, and the local Chrome MCP helper must be enabled.
Each new remote conversation gets a private mount and Claude configuration directory. Remote AI attempts to
unmount it when the conversation is archived or the desktop worker shuts down. This first version applies
to new Claude conversations; it does not migrate an existing local Claude session to a different host.

## Implementation

- `apps/desktop/cli-gui` owns the public Paseo SDK adapter and JSONL worker.
- `apps/desktop/src-tauri/src/cli_gui` validates requests and manages the worker asynchronously.
- `shared/cli-gui` owns the provider contracts, session links, timeline projection and CLI-specific controls.
- Remote requests reuse the authenticated chat transport's `cliGui` operation and existing event stream.

Every operation verifies the conversation's provider and Remote AI ownership. Approval responses must match
both a currently pending request and its exact provider action ID. Messages use client-generated IDs. Drafts
are separate for each conversation, and stale history responses cannot replace a newer selection.

The pinned public SDK exposes interruption through `agent.reload()`. Stop interrupts the current turn and
reopens the same native session with its history. There is no private SDK import. Runtime upgrades must verify
this behavior, the provider configuration schema and the projected-history cursor contract.

## Verification

Run the desktop build, `cli-gui/*.test.ts` using the desktop Vitest config, and `cli_gui` Rust tests plus Clippy.
`apps/desktop/scripts/test-cli-gui-accounts.mjs` installs and runs the official Claude and Gemini executables
in `.codex-tmp/cli-gui-accounts` against a controlled account-proxy fixture. It verifies model selection,
isolated side questions, same-turn steering and real CLI replies without making paid model requests.
Pass a local Codex executable as the first argument
to run all six changes of provider through the production Agent Hub controller and real CLI processes.
The test starts an isolated Codex home with a local Responses server, checks that each model request contains
the previous message, then verifies the ordered transcript after a cold restart. Rust HTTP tests verify the shared GUI
provider route and credential isolation. `test-cli-gui-acp.mjs` exercises the real daemon against a deterministic ACP executable, including
permission round trips, restart history, interruption and archived history. Run it directly with
`node apps/desktop/scripts/test-cli-gui-acp.mjs`. It builds its own host and npm progress helper, installs
the pinned runtime in a new temporary directory, then repeats the scenario using that installation's cache.
No previous smoke run or readiness marker is required. Each pass has a deadline. The test cleans its own
processes and temporary directory without touching other smoke caches. Process failure and timeout coverage
runs with `node --test apps/desktop/scripts/cli-gui-acp-process.test.mjs`.

The suite in `apps/desktop/e2e/cli-*.pw.ts` exercises the production local/remote/Web UI with controlled transport fixtures.
It covers per-conversation selection, distinct versions, exact approval choices, history, one-click installation,
official documentation links, language switching, light/dark themes, 14/20 px font preferences and wide/narrow
desktop windows. The switch tests assert editor identity, all six directions, queue edits, failed first sends
and reopening the original conversation. Screenshots are written to `.codex-tmp/agenthub-unified/screens`.
The deterministic proxy fixtures do not exercise paid accounts.

For Native, run `npm run check`, `npm test`, `npm run check:i18n`, `npm run export:android` and
`npm run export:ios` inside `apps/native`. Build the isolated Android visual fixture from its `android/` directory:

```powershell
.\gradlew.bat assembleRelease -I ../scripts/fixtures/cli-gui.init.gradle -PreactNativeArchitectures=x86_64
$env:ANDROID_SERIAL = 'emulator-5554'
node ../scripts/test-cli-gui-android.mjs
```

The fixture uses the production native Codex conversation and a deterministic remote transport. Set
`CLI_UI_SETTINGS_ONLY=1` for a focused visual check of the settings sheets. The full run covers light
and dark themes at system font scales 1.0 and 1.3. Physical Android and iOS visual checks remain separate.
Mobile Web coverage runs from the parent with `npx playwright test --config scripts/playwright.native-cli-web.config.mts
--tsconfig scripts/tsconfig.native-cli-web.json`. Evidence goes to `apps/native/.codex-tmp/cli-gui-evidence`
and `.codex-tmp/native-cli-evidence` respectively. These checks do not run paid models or publish an app release.
