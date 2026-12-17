# StateRoot for Agent Plugins

Use the setup plugin when you need to install StateRoot. Use the CLI to build a package for a particular project when your agent supports [Agent Plugins](https://agent-plugins.org/specification).

## Install StateRoot

The `agent-plugin/` directory is a self-contained Agent Plugins 1.1 package. Point your plugin manager at this directory and ask your agent to **set up StateRoot**. The `stateroot-setup` skill includes the installer checks and references. It hands over to the built-in StateRoot skill after setup.

This discovery package has no checkout binding. It cannot start hooks or an MCP server against an arbitrary project. Existing installations keep their native integrations.

## Connect a project

Use a CLI with `stateroot plugin build --help` available. The bootstrap installer pins v0.2.21, which predates this command. Until a newer release ships, use a build from this source tree on the client's PATH.

Ask your agent to build a local plugin for the checkout or StateRoot fork you want it to work in. For example, from an initialized checkout in a trusted workspace, with Copilot CLI:

```sh
stateroot plugin build --harness copilot --out "$HOME/my-project-copilot"
copilot --plugin-dir "$HOME/my-project-copilot"
```

Give the folder trust only when you trust its configuration. Copilot CLI 1.0.128 required a trusted folder for portable hooks in our local test. Use the client's own trust controls. Verify the loaded package with `copilot --plugin-dir "$HOME/my-project-copilot" plugin list`.

For clients limited to Agent Plugins 1.0, generate a package containing the skill and MCP configuration and keep native hooks installed:

```sh
stateroot plugin build --harness codex --format 1.0 --out "$HOME/my-project-codex"
```

For Codex, register this directory as a local plugin in a [local marketplace](https://developers.openai.com/plugins/build/plugins) and enable it only for the intended checkout. Codex CLI 0.178.0 accepted the 1.0 format in our test. The format does not deliver portable hook events.

The generated package is **machine-local**. It contains a checkout path and a binding to the project, directory and lineage. Never publish it or enable it across unrelated projects. MCP calls address that checkout even when launched from the plugin directory. Credentials stay out of the package.

- The build report lists generated hooks and events owned by native integrations. Native StateRoot hooks take precedence. If the client has a separately managed StateRoot server, use `--no-mcp` to avoid registering another.
- A 1.1 package can target Copilot, Codex, Cursor, Antigravity or Kiro. Check the client's version and event support. Kiro is portable-only. A generated package does not prove the client ran its hooks.
- Session start and prompt submission use the existing context delivery policy. Tool observations preserve native input and results. Copilot omits the pre-tool hook to preserve tool permission behavior. Declared capture exclusions cover recognized file profiles, including both sides of moves.
- Stop can request one follow-up for pending peer mail at the end of a normal response. It cannot wake an idle session or guarantee a reply. Keep native support for idle wake, compaction and transcript recovery.
- After an update, checkout move, fork change or native integration change, build a new directory and switch the client to it. Keep the old directory for rollback. To remove, disable or uninstall the package in the client and remove only its generated directory. The project store, native configuration and background service stay in place.

## Build and check the setup package

Edit the canonical files in `skills/stateroot/`, then regenerate from the repository root. The checked-in copy under `agent-plugin/skills/` makes direct installs work without access to parent paths. CI checks for drift.

```sh
python3 packaging/agent-plugin/build.py
python3 packaging/agent-plugin/build.py --check --zip /tmp/stateroot-setup.zip
```
