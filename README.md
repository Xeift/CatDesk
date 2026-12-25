# CatDesk

**English** | [繁體中文](README.zh-TW.md)

An open-source tool that lets you use ChatGPT Chat as a local coding agent. No reverse engineering, no API, no Codex, no Work mode. A ChatGPT Plus subscription is enough.

<p align="center">
  <img src="docs/images/catdesk_preview.gif" alt="CatDesk in ChatGPT Web"><br>
  <em>CatDesk in ChatGPT Web</em>
</p>

# Disclaimer

This is an independent open-source project and is not affiliated with or endorsed by OpenAI. We built it as a personal tool and decided to open-source it. Some features are still buggy and may cause unexpected behavior. Use it at your own risk. We are not responsible for any loss caused by this tool. It is strongly recommended to run it inside a VM or container.

# Why CatDesk?

Codex ~~has a very generous weekly quota and resets usage frequently~~ (maybe not anymore) compared to Antigravity ~~who's good at good morning~~ (now Neon is AGI) and Claude Code ~~RIP 5h quota 💀~~ (now Opus 5.5 is better and has a more generous quota lol). That's why we love OpenAI so much.

<p align="center">
  <img src="docs/images/codex_2x_usage.png" alt="Codex reset usage frequently🙏" width="700"><br>
  <em>Codex used to reset usage frequently🙏</em>
</p>

However, the quota runs out very quickly if you work on a large project.

<p align="center">
  <img src="docs/images/no_remaining_usage.png" alt="We used up our Codex quota on the first day after it reset" width="700"><br>
  <em>We used up our Codex quota on the first day after it reset</em>
</p>

Then you need to wait another 7 days. What are you going to do for the rest of the week?

Here's the solution: most people with a Plus subscription do not use even 10% of their weekly thinking messages.

**_So why not use your 3,000 weekly messages for coding?_**

That's the idea behind CatDesk! It gives ChatGPT Web tools like `write` and `run_command` to edit files on your computer.

<p align="center">
  <img src="docs/images/thinking_usage_limits.png" alt="ChatGPT reasoning usage limits for GPT-5.5, GPT-5.6 and GPT-6" width="700"><br>
  <em>GPT-5.5 Era: <a href="https://web.archive.org/web/20260519111010/https://help.openai.com/en/articles/11909943-gpt-55-in-chatgpt#:~:text=If%20you%E2%80%99re%20on%20Plus%20or%20Business%2C%20you%20can%20manually%20select%20GPT%2D5.5%20Thinking%20from%20the%20model%20picker%20with%20a%20usage%20limit%20of%20up%20to%203%2C000%20messages%20per%20week.">3,000 messages/week</a><br>
  GPT-5.6 Era: <a href="https://web.archive.org/web/20260710134918/https://help.openai.com/en/articles/20001354-gpt-56-in-chatgpt#:~:text=Usage%20limits-,GPT%2D5.6%20uses%20the%20existing%20ChatGPT%20limits%20for%20automatic%20reasoning%2C%20manually%20selected%20reasoning%2C%20and%20Pro.,-Limits%20depend%20on">existing ChatGPT limits</a><br>
  GPT-6 Sol Era: <a href="https://web.archive.org/web/20261007214140/https://help.openai.com/en/articles/20001354-gpt-6-and-other-models-in-chatgpt#:~:text=If%20you%20reach%20a%20Thinking%20limit%2C%20ChatGPT%20may%20continue%20with%20another%20available%20model.">unknown</a><br>
  GPT-6.2 Sol Era: <a href="https://web.archive.org/web/20261203192300/https://help.openai.com/en/articles/20001354-gpt-6-and-other-models-in-chatgpt#:~:text=If%20you%20reach%20a%20Thinking%20limit%2C%20ChatGPT%20may%20continue%20with%20another%20available%20model.">unknown</a><br>
  Chat/Work Merge: <a href="https://web.archive.org/web/20261101052227/https://help.openai.com/en/articles/20001625-understanding-chatgpt-and-codex-usage-limits#:~:text=Starting%20in%20December%2C%20Plus%2C%20Pro%2C%20and%20Business%20plans%E2%80%99%20usage%20allowance%20will%20be%20shared%20across%20ChatGPT%20and%20Codex">consume Work/Codex usage</a></em>
</p>

> [!NOTE]
> ~~Although custom connectors are a valid and normal official feature of ChatGPT Chat mode, which is totally fine to use and will not lead to a ban, I believe OpenAI will eventually kill this kind of tool because of the lack of compute. It will probably:~~
>
> - ~~Introduce usage limits for custom connectors~~
> - ~~Merge Chat and Work Mode, with no separate limits anymore~~
>
> ~~There have been some signs recently. For example, the reasoning time for GPT-5.6 Sol High has been reduced from 102 mins → 25 mins, and GPT-6 Sol/Astra are not being added to Chat mode for Plus users (at least for now). I believe this kind of project will not last long (maybe until the end of 2026?), but I'll try my best to maintain CatDesk in the meantime.~~
> 
> Update: OpenAI actually announced on Nov 1st that they will merge Chat and Work starting in December. So, Thinking mode in Chat will no longer have separate usage limits. The table below shows the new usage limits: 
>
> **Consumes Work/Codex usage?**
>
> | Chat model / mode | Before Dec 2026 | After Dec 2026 |
> | --- | :---: | :---: |
> | GPT-6.2 Sol (Instant) | ❌ | ❌ |
> | GPT-6.2 Sol (Thinking) | ❌ | ✅ |
> | GPT-6 Sol (Instant) | ❌ | ❌ |
> | GPT-6 Sol (Thinking) | ❌ | ✅ |
> | GPT-6 Astra (Pro) | ❌ | ❓ |
> | GPT-5.6 Sol (Instant) | ❌ | ❌ |
> | GPT-5.6 Sol (Thinking) | ❌ | ✅ |
> | GPT-5.6 Sol (Pro) | ❌ | ❓ |
> 
> So, if you're building complex systems, **I'd strongly recommend switching to Dots instead of using ChatGPT + CatDesk**. Dots' subagents have separate usage limits, and you can even create GPT-6/6.2 Astra Ultra subagents. You can also use **Dots + CatDesk**. I've been using this for a good while.
> 
> Instant is still good for quick prototyping or doing simple tasks (maybe centering a div lol). But for complex systems, I recommend NOT wasting your time on Instant. The CoT is too short, so it can't understand complex stuff. Trust me.

# How does this work?

1. A ChatGPT Plus or above subscription is required.
2. CatDesk runs as a local MCP server on your computer. It has the ability to run commands and edit files, just like Codex.
3. You can connect ChatGPT Web to CatDesk using a Custom Connector, which is a feature available only to Plus and Pro users.
4. Done! Now ChatGPT Web can control your computer and code on it.

In short,

```text
ChatGPT Web + CatDesk
= a stripped-down version of Codex
= OpenClaw without cron and other active utilities
```

We tried this with GPT-5.2 before, and the results were poor. However, **GPT-5.4 Thinking is now really good at tool calling and computer use.** The first time we tried it with GPT-5.4, we were surprised by how well it worked. GPT-5.5 and GPT-5.6 are even smoother, and GPT-5.6 is extremely good at using CatDesk. It's also very fast.

# Differences between ChatGPT Chat + CatDesk, Codex, and the API (let's say Plus plan)

|       | ChatGPT Chat + CatDesk                             | Codex                   | OpenAI API           |
| ----- | -------------------------------------------------- | ----------------------- | -------------------- |
| Usage | 3,000 messages/week                                | Generous weekly quota   | Pay as you go        |
| Pros  | Stable, no extra fee, and nearly unlimited\* quota | Stable and no extra fee | Stable               |
| Cons  | Not as smooth as native Codex                      | Runs out very quickly   | Tokens are expensive |

\*Let's say you sleep 6 hours a day and use CatDesk every day. In that case, you can send 3,000 / (24 - 6) / 7 = 23.8 messages per hour. Since thinking and tool calls take time, it is very difficult to use up your weekly 3,000 message limit.

# Similar projects

If you don't want to use CatDesk, here are some similar projects you can try:

| Project | Description |
| --- | --- |
| [Desktop Commander](https://github.com/wonderwhy-er/DesktopCommanderMCP) | General-purpose MCP server for local filesystem, terminal, process management, editing, and automation. |
| [DevSpace](https://github.com/Waishnav/devspace) | Self-hosted MCP server that brings a Codex-style coding workflow to ChatGPT and other MCP-capable hosts. |
| [CodexPro](https://github.com/rebel0789/codexpro) | Local MCP coding tools for ChatGPT, scoped to explicitly allowed repositories. |
| [ChatGPT Local Coder](https://github.com/hoangcoderr/chatgpt-local-coder) | Self-hosted MCP server that gives ChatGPT Web filesystem, shell, Git, patching, and project-context tools. |
| [Local Coding Agent](https://github.com/LongNgn204/local-coding-agent) | Local MCP coding workspace for ChatGPT Web and other MCP clients. |
| [Proxide](https://github.com/tt-a1i/proxide) | Agent-agnostic workspace bridge for using web-based models with local repositories through MCP or a browser fallback. |
| [codex-mcp](https://github.com/mollehxh/codex-mcp) | Small MCP server exposing a Codex-like workspace interface over stdio or HTTP. |

Feel free to fork CatDesk and make your own version!

> [!NOTE]
> We do not own or maintain any of the projects listed above. They are included here for informational purposes only.

# Who needs this?

- People who used up their Codex quota on the first few days after it reset (us🥺)
- People who are working on web development and crawlers. (CatDesk enables ChatGPT Web to read elements and control your browser tab through chrome-devtools-mcp integration.)

# Quickstart

> [!CAUTION]
> This tool is very powerful and can potentially wipe your whole disk or produce unexpected results.
> Run it inside a VM or container (DevContainer is a good option).
> Treat it like OpenClaw, keep it containerized and isolated.

1. Install CatDesk globally with npm.

   ```bash
   npm i -g catdesk --allow-scripts=catdesk
   ```

2. Run CatDesk.

   ```bash
   catdesk
   ```

   First choose `[1] Control Computer`, `[2] Control Browser`, or `[3] Both`. Then choose `[1] Read & write` or `[2] Read-only`. Press Esc on the second screen to go back. Neither choice has a default or is remembered; choose both on every launch. `s` opens Settings for other preferences, not tool permissions.

   By default, enter your **ngrok authtoken** and **static domain** from the [ngrok dashboard](https://dashboard.ngrok.com/get-started/setup). CatDesk saves them for future launches. If you prefer to use your own domain, see [Cloudflare Tunnel](#cloudflare-tunnel) before starting CatDesk.

3. Wait for the TUI to show the MCP Server URL.

4. Open [ChatGPT connector settings](https://chatgpt.com/plugins#settings/Connectors?create-connector=true&redirectAfter=%2Fplugins).

5. In the pop-up window, fill in the connector form:
   - Name: `CatDesk` or any name you like
   - MCP Server URL: the full URL shown in CatDesk TUI
   - Authentication: `None`

6. Click `I understand and want to continue`.

7. Click `Create`, then click `Connect`.

   - Permission defaults to **Allow read actions**. For the smoothest experience, we recommend **Allow all actions** (equivalent to Codex's `--yolo`; use with caution).

8. Add this to your ChatGPT `Custom instructions`:

```text
CatDesk is a coding tool and a custom connector. Always use CatDesk if the user wants to do anything related to file operations. Always call `catdesk_instruction` after `list_resources`, and follow the instructions it contains.
```

9. Start using the connector from ChatGPT Web. Some important tips:

- We recommend letting ChatGPT decide which connector to use automatically. You can manually select the connector using `/` or `@`. This way, ChatGPT can only access the connector you selected, which may improve stability. However, the downside is that `web.search` and `web.open` will be disabled, which means it can't search for the latest information. The `web` tool and a custom connector cannot be used at the same time.

<table align="center">
  <tr>
    <td align="center">
      <img src="docs/images/connector_slash.png" alt="Select CatDesk from the slash command menu" width="300"><br>
      <em>Select CatDesk manually with <code>/</code></em>
    </td>
    <td align="center">
      <img src="docs/images/connector_at.png" alt="Select CatDesk from the at-sign menu" width="300"><br>
      <em>Select CatDesk manually with <code>@</code></em>
    </td>
  </tr>
</table>

- To improve performance and avoid high memory usage, we strongly recommend **opening a new session for every small feature**. Library handoff is disabled by default; enable it in TUI Settings only when ChatGPT Library Search is available and you want cross-chat continuity. When enabled, ask ChatGPT to use `create_handoff` before switching chats. CatDesk prepares a `catdesk_handoff_<workspace-name>_<short-id>.md` artifact containing the current goal, completed work, important decisions, validation, next steps, and Git context; ChatGPT then saves it to the persistent Library instead of writing the workspace. On the next session, `catdesk_instruction` tells ChatGPT to search Library using the full workspace identity prefix `catdesk_handoff_<workspace-name>_<short-id>`, not just the workspace name. With one exact workspace match it reads the handoff and deletes it only after a successful read; with multiple exact matches it asks which one to use first. Do not put credentials, tokens, passwords, or other secrets in a handoff. CatDesk can become extremely laggy after 50+ tool calls.
<p align="center">
  <img src="docs/images/high_ram_usage.png" alt="3.9 GB Memory usage🥹" width="300"><br>
  <em>3.9 GB Memory usage🥹</em>
</p>

- If you change MCP-related settings (including the tool mode or enabling/disabling the widget), you will need to start a new chat and refresh CatDesk in [settings](https://chatgpt.com/#settings/Plugins). The most reliable way is to remove CatDesk and reinstall it (steps 2–7).

<table align="center">
  <tr>
    <td align="center">
      <img src="docs/images/refresh_catdesk.png" alt="Refresh CatDesk in ChatGPT settings" width="500"><br>
      <em>Refresh CatDesk in ChatGPT settings</em>
    </td>
    <td align="center">
      <img src="docs/images/remove_catdesk.png" alt="Remove CatDesk from ChatGPT settings" width="500"><br>
      <em>Remove CatDesk from ChatGPT settings</em>
    </td>
  </tr>
</table>

# Headless startup

Set up the tunnel and ChatGPT connector in the interactive CatDesk once. Then run from your workspace, or set `WORKSPACE_ROOT`:

```sh
catdesk --headless --mode computer --access read-write
```

Headless mode runs without a TUI or prompts. Specify both `--mode` (`computer`, `browser`, or `both`) and `--access` (`read-write` or `read-only`) each time. No choice is inferred or saved. Headless browser control is available on Linux and macOS. Select a browser in interactive CatDesk first and start that browser with a local remote debugging port before launching headless CatDesk; it does not open a browser for you.

During ngrok startup, CatDesk retries temporary network failures up to five times within a 90-second total deadline. Invalid credentials, certificates, and configuration errors stop immediately.

To use your own authenticated reverse proxy or tunnel instead, add `--local-only`:

```sh
catdesk --headless --mode computer --access read-write --local-only
```

No existing tunnel configuration is required. The shared Router listens on `127.0.0.1:3200` and routes sessions to workspaces as usual, without launching ngrok or Cloudflare. As in normal startup, specifying `PORT` instead runs a standalone workspace on that port. The existing secret MCP path is `/<mcpSlug>/mcp`; CatDesk creates and saves `mcpSlug` in `~/.catdesk/config.toml` if necessary, and reuses it on restart. Keep it private and configure your own proxy to forward to that endpoint. All workspaces using the shared Router must use the same tunnel mode; stop them before switching between local-only and tunneled startup.

Keep the process running through your own launcher or service manager. On Windows, a [Task Scheduler action](https://learn.microsoft.com/en-us/windows/win32/taskschd/execaction) can run `catdesk.exe` directly with the same arguments and the workspace as its **Start in** directory. CatDesk does not install a service or change Windows startup settings. Stop a foreground run with Ctrl+C; on Unix you can also send SIGTERM.

Use one running Workspace for unattended binding of new ChatGPT conversations. With multiple Workers, a new conversation still needs a workspace selection in an interactive CatDesk TUI.

# Dashboard layout

Press `l` on the running dashboard to edit **Status**, **Router**, **Logs**, and **Binagotchy** (when visible) without changing their current positions. Drag a title to the center of another panel to swap them, or to one of its edges to dock there. Drag a divider to resize the adjacent panels, including the divider between Status and Binagotchy in the default layout. Click `[×]` by a panel title to hide it, or press `a` to add a hidden panel back.

Press `l` again to save the layout for future launches, `Esc` to discard your changes, or `r` to restore the default layout in the editor. If the terminal becomes too small, CatDesk temporarily uses its default layout without overwriting your saved one.

# Cloudflare Tunnel

1. Quit any other CatDesk workspaces. Add your domain to Cloudflare and install [cloudflared](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/downloads/) on the computer running CatDesk. Make sure `cloudflared` is on `PATH`.
2. In the CatDesk launcher, press `s` and choose **Tunnel provider → Cloudflare**. For a new tunnel, go to **Networking → Tunnels → Create Tunnel** in the [Cloudflare dashboard](https://developers.cloudflare.com/tunnel/get-started/). Under **Install and Run**, copy a command that includes the token (the manual run or service install command) and paste it into CatDesk, or paste just the token. Press Enter. CatDesk extracts the token and starts a temporary connection. Do not run the copied command.
3. Wait for the Cloudflare dashboard to detect the connection, then click **Continue**. In **Networking → Tunnels**, open that tunnel. On its **Routes** tab, select **Add route → Published application**. Choose a dedicated **Subdomain** (such as `catdesk`) and your **Domain**. Leave **Path** blank and set **Service URL** to `http://127.0.0.1:3200` with no trailing slash. Select **Add route**.
4. In CatDesk, enter the **Full hostname** and press Enter to save. CatDesk closes the temporary setup connection. If you already saved a token and hostname, you can keep the token and go straight to the hostname step.
5. Press Esc to return to the launcher and start CatDesk normally, without setting `PORT`. Wait for the MCP Server URL, then use the full URL in ChatGPT with authentication set to `None`. If you previously used ngrok, update the connector or create a new one for the new URL.

Keep the Tunnel token and the full MCP URL private. The token is for `cloudflared`, not ChatGPT authentication. This setup is for fixed hostnames, not Quick Tunnels or Cloudflare Access.

# Multiple workspaces with one connector

CatDesk can keep one public ChatGPT connector while multiple local CatDesk processes are open in different workspaces.

Start CatDesk normally in the first project:

```bash
cd ~/ProjectA
catdesk
```

The first command launches a **separate background router process** on port `3200`, hosting the single public connector and its selected tunnel. The foreground CatDesk runs as a workspace worker on a port in `3201`–`3299`. Start CatDesk again from another project:

```bash
cd ~/ProjectB
catdesk
```

The new foreground process also runs as a workspace worker on a free local port in `3201`–`3299`, without opening another tunnel or connector.

For `tools/call`, CatDesk requires `_meta["openai/session"]`, an anonymized conversation identifier. The router's `tools/list` exposes CatDesk computer tools and discovers browser tools directly from `chrome-devtools-mcp` on the first discovery request, without consulting live workers or requiring a session ID. It starts `chrome-devtools-mcp` to fetch the actual tool schemas and caches successful discovery for the router process; a failed discovery returns `DevToolsDiscoveryUnavailable` and can be retried by a subsequent `tools/list` request. If only one live workspace is available, a new session binds there automatically, and multiple sessions may share that workspace. If multiple live workspaces are available, CatDesk pauses the first tool call and asks the user in TUI which workspace to bind. After binding, each session must call `catdesk_instruction` successfully before it can use other tools. The selected worker returns the tool names enabled in that workspace; the connector's global `tools/list` remains unchanged. If a session is bound again, it must read the instructions for the new binding. Later tool calls stay in the selected workspace. If the bound worker does not support a requested tool, it returns an error. The router never migrates a bound session. CatDesk stores the local workspace/session mapping in `~/.catdesk/workspace_id.toml`.

This means Project A and Project B can stay isolated behind their own CatDesk workspace guards while sharing one ChatGPT connector. Restarting CatDesk inside a workspace clears that workspace's existing session bindings, so those conversations resolve a workspace again on their next tool call. The separate background router on port `3200` stays alive while workers are registered, and workers attempt to restore it if the Router stops. Connector settings (MCP slug, tunnel provider, and hostname) cannot be changed while other CatDesk workspaces are active. Quit the other workspaces first, then make the change before starting services. The connector and other global preferences remain shared in `~/.catdesk/config.toml`. The control scope and tool permissions are not saved; each worker keeps the choices made at its own launch.

# Stack

| Part | Stack |
| --- | --- |
| Core | Rust |
| MCP server | Custom implementation (no SDK) |
| MCP protocolVersion | `2026-07-28` |
| Server | Axum + Tokio |
| TUI | Ratatui |
| Tunnel | ngrok or Cloudflare Tunnel |
| Browser control | chrome-devtools-mcp |
| Widget | HTML + JavaScript |
| Distribution | npm |

# Tools

`Read & write` exposes 10 local tools (11 with Library handoff), and `Read-only` exposes 3 (4 with handoff).

CatDesk's local tools in `multi-tools` mode are:

| Tool                  | Type  | What it does                                                               |
| --------------------- | ----- | -------------------------------------------------------------------------- |
| `catdesk_instruction` | Guide | Returns CatDesk usage instructions and render Binagotchy                   |
| `read`                | Read  | Reads one or more text files from the workspace                            |
| `search`              | Read  | Searches workspace text with `rg`, `grep`, or built-in search              |
| `write`               | Write | Creates or overwrites a file                                               |
| `edit`                | Write | Applies guarded replace/range edits atomically                             |
| `create_handoff`      | Read  | Optional: prepares a workspace-specific Library handoff without changing the workspace |
| `delete`              | Write | Deletes a file or directory                                                |
| `run_command`         | Shell | Runs a short shell command and waits for completion                        |
| `start_command`       | Job   | Starts a long-running shell command and immediately returns a job ID       |
| `poll_command`        | Job   | Reads incremental output and status from a background command              |
| `cancel_command`      | Job   | Stops a background command and its child process tree                      |

Long-running commands are deliberately decoupled from the lifetime of an MCP HTTP request. Builds, compilation, dependency installation, long test suites, and development servers should use `start_command`, then `poll_command` with the returned cursor. Poll responses are bounded; if `hasMoreOutput` is true, keep polling with `nextCursor` even after the command reaches a terminal state to drain the remaining buffered output. `run_command` remains the simpler path for short commands and has a 120-second maximum timeout.

If browser mode is enabled, CatDesk can also expose extra browser/devtools tools. Those are provided by the browser bridge, so the exact list depends on your environment.

`search` uses `rg` when it is available, falls back to `grep`, then falls back to CatDesk's built-in scanner. Installing ripgrep is optional, but gives the best search performance and behavior.

# Context window

According to [the blog](<https://help.openai.com/en/articles/11909943-gpt-53-and-gpt-54-in-chatgpt#:~:text=Thinking%20(GPT%E2%80%915.4%20Thinking)>) and [the code](https://github.com/openai/codex/blob/main/codex-rs/models-manager/src/model_info.rs#L85), the context window in ChatGPT web is different from Codex.

| Tier | CatDesk + ChatGPT Web (in + out = sum) | Codex CLI (sum)        |
| ---- | -------------------------------------- | ---------------------- |
| Plus | 128K + 128K = 256K                     | 258K (1M experimental) |
| Pro  | 272K + 128K = 400K                     | 258K (1M experimental) |

# FAQ

## Can the red CSP button be turned off?

<table align="center">
  <tr>
    <td align="center">
      <img src="docs/images/csp_button.png" alt="The red CSP button shown in tool calls" height="96"><br>
      <em>The red CSP button</em>
    </td>
    <td align="center">
      <img src="docs/images/enforce_csp.png" alt="Advanced connector settings with Enforce CSP in developer mode" height="96"><br>
      <em><code>Enforce CSP in developer mode</code> in Advanced connector settings</em>
    </td>
  </tr>
</table>

Yes. Open [Advanced connector settings](https://chatgpt.com/#settings/Connectors/Advanced) and turn on `Enforce CSP in developer mode`. That setting removes the red button. CatDesk automatically adds the current public tunnel domain to the widget CSP, so the widget should keep working with CSP enforcement enabled.

## Already connected. Why does it ask to connect again and again?

There doesn't seem to be any obvious pattern for when the connector triggers `Connect`. We're sure it's not triggered by the tool call count, but we don't know the exact reason.

<table align="center">
  <tr>
    <td align="center">
      <img src="docs/images/connect1.png" alt="Connector asks to connect again" width="700"><br>
      <em>Connector asks to connect again</em>
    </td>
    <td align="center">
      <img src="docs/images/connect2.png" alt="Connector asks to connect again (After you click Continue)" width="700"><br>
      <em>Connector asks to connect again (After you click Continue)</em>
    </td>
  </tr>
</table>

Looks like it was a bug, and they fixed it 🥳.

## Can CatDesk be used in other apps?

Yes, in theory. CatDesk may also work with other apps that support custom remote MCP servers, including Claude. (We don't think anyone will use CatDesk with Claude though, since Claude Chat mode and Claude Code share the same usage limits.)

However, CatDesk is built specifically for ChatGPT Chat and its Custom Connector (They renamed it to _Apps_, and now they renamed it again and call it _Plugins_, but to prevent confusion with _Application_, we still prefer to call it _Connector_) flow. ChatGPT Chat is the environment CatDesk is designed and tested for, so other apps may not work as smoothly.

## How does the input/output token be calculated?

CatDesk does not get official token usage numbers from ChatGPT Web. It estimates them locally with `o200k_base`, the same tokenizer family used by GPT-5.5-style models, so the numbers are useful, but still only estimates.

| Field          | Symbol | What it means                | Price                         |
| -------------- | ------ | ---------------------------- | ----------------------------- |
| `inputTokens`  | `↓`    | Tool input ≈ LLM output      | ≈ `$30.00 / 1M` output tokens |
| `outputTokens` | `↑`    | Tool output ≈ LLM input      | ≈ `$5.00 / 1M` input tokens   |
| `totalTokens`  | `Σ`    | `inputTokens + outputTokens` | `input price + output price`  |

CatDesk does not count:

- the full ChatGPT conversation
- hidden prompts or reasoning tokens
- other internal tokens on OpenAI's side

The loading animation is only a visual effect. ChatGPT Web does not stream partial MCP tool input/output into CatDesk, so the widget animates locally first and then locks to the estimated values when the real tool result arrives.

## What is workspace?

Workspace is the root directory CatDesk is allowed to work in.

By default, it is the directory where you launch CatDesk. You can also override it with `WORKSPACE_ROOT`.

File tools use this directory as their base path, and paths outside the workspace are rejected.

## Where should AGENTS.md go?

You can put it in 3 places.

1. Workspace root
2. `~/.catdesk/AGENTS.md`
3. `~/.codex/AGENTS.md`

CatDesk checks these locations for `AGENTS.md` in this order. This happens every time `catdesk_instruction` is called. You can also manually choose which `AGENTS.md` to use.

<p align="center">
  <img src="docs/images/set_agents_md.png" alt="Set AGENTS.md manually" width="500"><br>
  <em>Set AGENTS.md manually</em>
</p>

## What to do if the widget is blank?

<p align="center">
  <img src="docs/images/blank_widget.png" alt="Empty widget/function call" width="500"><br>
  <em>Empty widget/function call</em>
</p>

1. Simply refresh the page and reconnect the connector.
2. Stop the response and send the message again.

This is a bug on ChatGPT's side. There is nothing we can do about it, and changing the code will not solve the issue. This bug was probably introduced on Apr 15th.

# Safety

> [!CAUTION]
> Do **NOT** share the `MCP Server URL` with anyone. Anyone with the URL can access your computer.

The URL is made of these parts:

| Part         | Example                       | What it means                                |
| ------------ | ----------------------------- | -------------------------------------------- |
| Public URL   | `https://xxxx.ngrok-free.dev` | Your ngrok or Cloudflare hostname            |
| Random path  | `/Ab3kL9xQ2pTm7VhC`           | A random path generated on first launch      |
| MCP endpoint | `/mcp`                        | The actual MCP endpoint                      |

So the full URL looks like this:

```text
https://xxxx.ngrok-free.dev/Ab3kL9xQ2pTm7VhC/mcp
```

The selected hostname and random path are saved in `~/.catdesk/config.toml`. You can reuse the connector after restarting CatDesk as long as the full URL doesn't change.

# About Binagotchy

<p align="center">
  <img src="docs/images/binagotchy.gif" alt="Binagotchy!" width="500"><br>
  <em>Binagotchy!</em>
</p>

The character is a cute shark-cat! We actually made this before CatDesk and decided to put it in the project.

By default, CatDesk will generate a random Binagotchy every time you start it. If you see a cute one, you can set it as your partner on the launch screen. The system will also automatically save every Binagotchy in `~/.catdesk/binagotchy`. You can download it too (or, to be accurate, export it)! Both `.png` and `.gif` are supported. Feel free to use it anywhere. This project and Binagotchy are both under the MIT License. By the way, Binagotchy is generated using pure scripts and does not use any text-to-image or diffusion model.
