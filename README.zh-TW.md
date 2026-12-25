# CatDesk

[English](README.md) | **繁體中文**

一個開源工具，讓你直接把 ChatGPT Chat 模式當成本機 coding agent 用。不做逆向工程、無需 API、不用 Codex/Work 模式，有 ChatGPT Plus 訂閱就行。

<p align="center">
  <img src="docs/images/catdesk_preview.gif" alt="CatDesk in ChatGPT Web"><br>
  <em>在 ChatGPT 網頁版中使用 CatDesk</em>
</p>

# 免責聲明

這是個獨立的開源專案，與 OpenAI 官方無關。原本只是自用，後決定開源。目前有些功能還有 bug，可能出現非預期行為，請自行承擔使用風險。若因使用本工具造成任何損失，我們不負相關責任。強烈建議放在 VM 或 container 中跑。

# 為什麼要用 CatDesk？

跟 Antigravity ~~（很會 Good Morning）~~（現在 Neon 已經是 AGI 了）和 Claude Code ~~（5 小時額度上香\|/）~~（現在 Opus 5.5 更強，額度也更大方 lol）相比，Codex ~~的週額度真的便宜大碗（還經常重置）~~（現在可能不再是這樣了）。這也是我們愛 OpenAI 的原因。

<p align="center">
  <img src="docs/images/codex_2x_usage.png" alt="Codex reset usage frequently🙏" width="700"><br>
  <em>Codex 以前常常重置用量🙏</em>
</p>

但如果你跑大型的專案，額度還是燒很快。

<p align="center">
  <img src="docs/images/no_remaining_usage.png" alt="We used up our Codex quota on the first day after it reset" width="700"><br>
  <em>Codex 額度重置後第一天就燒完了（舊圖，現在有神聖的 5 小時額度）</em>
</p>

接下來就得等個漫長的 7 天。那這幾天怎麼辦？

答案很簡單：大多數 Plus 使用者連每週 Thinking 訊息額度的 10% 都用不到。

**_那為什麼不把每週 3,000 則訊息拿來寫程式？_**

這就是 CatDesk 的思路！它會把 `write`、`run_command` 這類工具接到 ChatGPT 網頁版，讓 ChatGPT 可以直接改你電腦上的檔案。

<p align="center">
  <img src="docs/images/thinking_usage_limits.png" alt="ChatGPT reasoning usage limits for GPT-5.5, GPT-5.6 and GPT-6" width="700"><br>
  <em>GPT-5.5 時期： <a href="https://web.archive.org/web/20260519111010/https://help.openai.com/en/articles/11909943-gpt-55-in-chatgpt#:~:text=If%20you%E2%80%99re%20on%20Plus%20or%20Business%2C%20you%20can%20manually%20select%20GPT%2D5.5%20Thinking%20from%20the%20model%20picker%20with%20a%20usage%20limit%20of%20up%20to%203%2C000%20messages%20per%20week.">每週 3,000 則訊息</a><br>
  GPT-5.6 時期： <a href="https://web.archive.org/web/20260710134918/https://help.openai.com/en/articles/20001354-gpt-56-in-chatgpt#:~:text=Usage%20limits-,GPT%2D5.6%20uses%20the%20existing%20ChatGPT%20limits%20for%20automatic%20reasoning%2C%20manually%20selected%20reasoning%2C%20and%20Pro.,-Limits%20depend%20on">沿用現有 ChatGPT 額度限制</a><br>
  GPT-6 Sol 時期： <a href="https://web.archive.org/web/20261007214140/https://help.openai.com/en/articles/20001354-gpt-6-and-other-models-in-chatgpt#:~:text=If%20you%20reach%20a%20Thinking%20limit%2C%20ChatGPT%20may%20continue%20with%20another%20available%20model.">未知</a><br>
  GPT-6.2 Sol 時期： <a href="https://web.archive.org/web/20261203192300/https://help.openai.com/en/articles/20001354-gpt-6-and-other-models-in-chatgpt#:~:text=If%20you%20reach%20a%20Thinking%20limit%2C%20ChatGPT%20may%20continue%20with%20another%20available%20model.">未知</a><br>
  Chat/Work 合併： <a href="https://web.archive.org/web/20261101052227/https://help.openai.com/en/articles/20001625-understanding-chatgpt-and-codex-usage-limits#:~:text=Starting%20in%20December%2C%20Plus%2C%20Pro%2C%20and%20Business%20plans%E2%80%99%20usage%20allowance%20will%20be%20shared%20across%20ChatGPT%20and%20Codex">消耗 Work/Codex 額度</a></em>
</p>

> [!NOTE]
> ~~Custom Connector 本來就是 ChatGPT Chat mode 官方支援的正常功能，用它完全沒問題，也不會因為這樣被 ban。不過我覺得 OpenAI 最後很可能會因為算力不足最終砍了這類工具。可能的做法：~~
>
> - ~~對 Custom Connector 加上用量限制~~
> - ~~把 Chat 和 Work 模式合併，不再分別計算額度~~
>
> ~~最近其實隱約有些跡象。例如 GPT-5.6 Sol High 的 reasoning time 從 102 分鐘縮到 25 分鐘，GPT-6 Sol/Astra 也沒有開放給 Plus 使用者在 Chat 模式用（至少目前如此）。我覺得這類專案大概撐不了太久（可能 2026 年底？），但在那之前我會盡我所能維護 CatDesk。~~
>
> 更新：OpenAI 居然真的在 11 月 1 日宣布，從 12 月起將合併 Chat 和 Work 模式。所以 Chat 的 Thinking 模式將不再有獨立額度。新的額度計算方式如下表：
>
> **是否消耗 Work/Codex 額度？**
>
> | Chat 模型 / 模式 | 2026 年 12 月前 | 2026 年 12 月起 |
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
> 所以，如果你在開發複雜的系統，**我強烈建議改用 Dots，別再用 ChatGPT + CatDesk**。Dots 的 subagent 有獨立額度，你甚至可以建立 GPT-6/6.2 Astra Ultra subagent。你也可以用 **Dots + CatDesk**，我自己已經這樣用了好一陣子。
>
> Instant 還是很適合快速做個 prototype 或處理一些簡單的任務（比如讓 div 置中 lol）。但如果是複雜的系統，我建議不要浪費時間在 Instant 上。它的 CoT 太短，沒辦法理解複雜的東西。相信我。

# CatDesk 如何運作？

1. 你需要 ChatGPT Plus 或更高階的方案。
2. CatDesk 會在你的電腦上跑個本機 MCP server，可以執行指令、修改檔案，功能跟 Codex 類似。
3. 再透過 Custom Connector 把 ChatGPT Web 接到 CatDesk。這個功能目前只有 Plus 和 Pro 使用者能用。
4. 完成！現在 ChatGPT Web 就能操作你的電腦、直接幫你寫程式。

簡單來說：

```text
ChatGPT Web + CatDesk
= 精簡版 Codex
= 少了 cron 和其他主動功能的 OpenClaw
```

我們以前拿 GPT-5.2 測過，效果很破。但現在 **GPT-5.4 Thinking 已經很會呼叫工具和操作電腦了。** 第一次用 GPT-5.4 跑 CatDesk 時，效果非常好。GPT-5.5、GPT-5.6 又更順，尤其 GPT-5.6 很會用 CatDesk，而且速度直接起飛。

# ChatGPT Chat + CatDesk、Codex 和 API 有什麼差別？（以 Plus 為例）

|       | ChatGPT Chat + CatDesk                    | Codex              | OpenAI API       |
| ----- | ----------------------------------------- | ------------------ | ---------------- |
| 用量  | 每週 3,000 則訊息                        | 很大方的每週額度   | 用多少付多少     |
| 優點  | 穩定、不用另外付費，額度幾乎用不完\*  | 穩定、不用另外付費 | 穩定             |
| 缺點  | 沒有原生 Codex 那麼順                    | 額度很快就會用完   | Token 很貴       |

\*假設你每天睡 6 小時，而且每天都在用 CatDesk，那每小時平均可以傳 3,000 / (24 - 6) / 7 = 23.8 則訊息。Thinking 和工具呼叫本身就需要時間，所以實際上很難把每週 3,000 則訊息全部用完。

# 類似專案

如果你不想用 CatDesk，也可以看看這些類似專案：

| 專案 | 說明 |
| --- | --- |
| [Desktop Commander](https://github.com/wonderwhy-er/DesktopCommanderMCP) | 通用型 MCP server，可操作本機檔案、終端機、程序，也支援編輯與自動化。 |
| [DevSpace](https://github.com/Waishnav/devspace) | 自架 MCP server，讓 ChatGPT 和其他支援 MCP 的平台也能有類似 Codex 的開發流程。 |
| [CodexPro](https://github.com/rebel0789/codexpro) | 給 ChatGPT 用的本機 MCP coding 工具，只能操作你明確允許的 repository。 |
| [ChatGPT Local Coder](https://github.com/hoangcoderr/chatgpt-local-coder) | 自架 MCP server，讓 ChatGPT Web 可以操作檔案、Shell、Git、patch，並讀取專案內容。 |
| [Local Coding Agent](https://github.com/LongNgn204/local-coding-agent) | 給 ChatGPT Web 和其他 MCP client 使用的本機 coding workspace。 |
| [Proxide](https://github.com/tt-a1i/proxide) | 不綁特定 agent 的 workspace bridge，可讓網頁版模型透過 MCP 或 browser fallback 操作本機 repository。 |
| [codex-mcp](https://github.com/mollehxh/codex-mcp) | 小型 MCP server，透過 stdio 或 HTTP 提供類似 Codex 的 workspace 操作介面。 |

歡迎直接 fork CatDesk，做你自己的版本！

> [!NOTE]
> 上面列出的專案都不是我們開發或維護的，僅供參考。

# 誰適合用？

- Codex 額度重置沒幾天就用光的人（我們🥺）
- 做 Web 開發或爬蟲的人。（CatDesk 整合了 chrome-devtools-mcp，讓 ChatGPT Web 可以讀取頁面上的元素並控制瀏覽器分頁。）

# 快速開始

> [!CAUTION]
> 這個工具權限很大，理論上可以把整顆硬碟刪光，也可能做出其他非預期操作。
> 請放在 VM 或容器裡執行（DevContainer 是個好選擇）。
> 把它當成 OpenClaw，盡量關在 container 中隔離好。

1. 用 npm 全域安裝 CatDesk。

   ```bash
   npm i -g catdesk --allow-scripts=catdesk
   ```

2. 執行 CatDesk。

   ```bash
   catdesk
   ```

   先選 `[1] 控制電腦`、`[2] 控制瀏覽器` 或 `[3] 兩者皆用`，再選 `[1] 讀寫` 或 `[2] 唯讀`。第二個畫面可按 Esc 返回。兩步都沒有預設值，也不會記住上次選擇，每次啟動都要選。`s` 開啟其他設定，不在裡面選工具權限。

   預設使用 ngrok。請到 [ngrok 後台](https://dashboard.ngrok.com/get-started/setup) 取得 **ngrok authtoken** 和**固定網域**並輸入，CatDesk 會儲存設定，下次直接沿用。如果想用自己的網域，請先看 [Cloudflare Tunnel](#cloudflare-tunnel)。

3. 等 TUI 顯示 MCP Server URL。

4. 開啟 [ChatGPT connector 設定](https://chatgpt.com/plugins#settings/Connectors?create-connector=true&redirectAfter=%2Fplugins)。

5. 在跳出的視窗裡填入：
   - Name：`CatDesk`，或任何你喜歡的名稱
   - MCP Server URL：CatDesk TUI 顯示的完整 URL
   - Authentication：`None`

6. 點 `I understand and want to continue`。

7. 點 `Create`，再點 `Connect`。

   - 預設權限是 **Allow read actions**。想用順一點的話，建議選 **Allow all actions**（相當於 Codex 的 `--yolo`；請自行評估風險）。

8. 把下面這段加到 ChatGPT 的 `Custom instructions`：

```text
CatDesk is a coding tool and a custom connector. Always use CatDesk if the user wants to do anything related to file operations. Always call `catdesk_instruction` after `list_resources`, and follow the instructions it contains.
```

9. 接下來就可以在 ChatGPT 網頁版用 CatDesk 了。幾個重要提醒：

- 建議讓 ChatGPT 自己決定什麼時候要用哪個 connector。你也可以用 `/` 或 `@` 手動指定 CatDesk；這樣 ChatGPT 只會存取你指定的 connector，有時會比較穩。缺點是 `web.search` 和 `web.open` 會被停用，也就沒辦法搜尋最新資訊。`web` 工具和 custom connector 目前不能同時使用。

<table align="center">
  <tr>
    <td align="center">
      <img src="docs/images/connector_slash.png" alt="Select CatDesk from the slash command menu" width="300"><br>
      <em>用 <code>/</code> 手動選擇 CatDesk</em>
    </td>
    <td align="center">
      <img src="docs/images/connector_at.png" alt="Select CatDesk from the at-sign menu" width="300"><br>
      <em>用 <code>@</code> 手動選擇 CatDesk</em>
    </td>
  </tr>
</table>

- 為了避免越聊越卡、記憶體越吃越多，我們強烈建議**每做一個小功能就開一個新 session**。Library handoff 預設關閉；只有在你能使用 ChatGPT Library Search，而且真的需要跨聊天接續工作時，再到 TUI 設定裡打開。啟用後，換聊天前請 ChatGPT 呼叫 `create_handoff`。CatDesk 會產生一份 `catdesk_handoff_<workspace-name>_<short-id>.md`，裡面會記錄目前目標、已完成項目、重要決定、驗證結果、下一步和 Git 狀態；ChatGPT 接著會把它存進可長期保存的 Library，不會寫進 workspace。下一個 session 呼叫 `catdesk_instruction` 時，ChatGPT 會用完整的 workspace 識別前綴 `catdesk_handoff_<workspace-name>_<short-id>` 搜尋 Library，不會只拿 workspace 名稱去找。如果只找到一份完全符合目前 workspace 的 handoff，就會讀取它，成功讀完後再刪除；如果找到多份，會先問你要用哪一份。不要把憑證、token、密碼或其他機密資料放進 handoff。工具呼叫超過 50 次之後，ChatGPT 畫面可能會開始變得非常卡。
<p align="center">
  <img src="docs/images/high_ram_usage.png" alt="3.9 GB Memory usage🥹" width="300"><br>
  <em>3.9 GB 記憶體用量🥹</em>
</p>

- 如果你改了 MCP 相關設定（例如 tool mode，或開啟／關閉 widget），需要開新聊天，並到 [設定](https://chatgpt.com/#settings/Plugins) 重新整理 CatDesk。最穩的做法是把 CatDesk 移除後重新安裝一次（步驟 2–7）。

<table align="center">
  <tr>
    <td align="center">
      <img src="docs/images/refresh_catdesk.png" alt="Refresh CatDesk in ChatGPT settings" width="500"><br>
      <em>在 ChatGPT 設定裡重新整理 CatDesk</em>
    </td>
    <td align="center">
      <img src="docs/images/remove_catdesk.png" alt="Remove CatDesk from ChatGPT settings" width="500"><br>
      <em>從 ChatGPT 設定裡移除 CatDesk</em>
    </td>
  </tr>
</table>

# Headless 啟動

先用互動模式設定好隧道和 ChatGPT 連接器。之後從 Workspace 目錄執行，或用 `WORKSPACE_ROOT` 指定目錄：

```sh
catdesk --headless --mode computer --access read-write
```

Headless 啟動不開 TUI，也不會跳出選單。每次都要指定 `--mode`（`computer`、`browser` 或 `both`）與 `--access`（`read-write` 或 `read-only`），CatDesk 不會猜測或儲存這兩個選項。Headless 瀏覽器控制支援 Linux 和 macOS。先在互動模式選好瀏覽器，再讓該瀏覽器開啟本機遠端除錯連接埠。Headless CatDesk 不會替你開瀏覽器。

ngrok 啟動時，CatDesk 會在 90 秒總時限內對暫時性網路錯誤最多重試五次。認證失敗、憑證無效或設定錯誤會立即停止。

若要使用自己的身分驗證反向代理或隧道，可加上 `--local-only`：

```sh
catdesk --headless --mode computer --access read-write --local-only
```

不需要既有隧道設定。共享 Router 會監聽 `127.0.0.1:3200`，維持原有的 Workspace 與 Session 路由功能，但不啟動 ngrok 或 Cloudflare。與一般啟動相同，若指定 `PORT`，則在該連接埠執行獨立 Workspace。原有的秘密 MCP 路徑為 `/<mcpSlug>/mcp`；必要時 CatDesk 會產生 `mcpSlug` 並儲存至 `~/.catdesk/config.toml`，重啟後繼續使用。請妥善保管，並將自己的代理設定為轉發至該端點。共用 Router 的 Workspace 必須使用相同隧道模式；切換 local-only 與隧道模式前，請先停止所有 Workspace。

可以交給自己的啟動器或服務管理工具。在 Windows，可用[工作排程器](https://learn.microsoft.com/en-us/windows/win32/taskschd/execaction)直接執行 `catdesk.exe`、帶入同樣參數，並把「開始位置」設為 Workspace。CatDesk 不會安裝服務或變更 Windows 開機設定。在終端機前景執行時可按 Ctrl+C 關閉；Unix 也可以送出 SIGTERM。

要讓新 ChatGPT 對話自動綁定，請只啟動一個 Workspace。有多個 Worker 時，新對話仍需要在其中一個 CatDesk TUI 選工作區。

# 調整主畫面版面

在執行中的主畫面按 `l`，就能調整 **狀態**、**Router**、**紀錄**，以及畫面上的 **Binagotchy**。進入編輯時會保留目前的版面。把面板標題拖到另一個面板中央可以互換，拖到邊緣可以排到那一側；拖分隔線則能調整兩邊的大小，預設版面的 Status 和 Binagotchy 之間也可以左右拖。點標題旁的 `[×]` 可隱藏面板，按 `a` 可以加回。

再按 `l` 儲存版面，下次啟動時會沿用；按 `Esc` 放棄這次的改動，按 `r` 則在編輯模式中還原預設版面。終端視窗太小時，CatDesk 會暫時顯示預設版面，不會覆蓋你儲存的配置。

# Cloudflare Tunnel

1. 先關閉其他正在執行的 CatDesk 工作區，把網域加到 Cloudflare。在執行 CatDesk 的電腦安裝 [cloudflared](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/downloads/)，確認終端機找得到這個指令。
2. 在 CatDesk 啟動畫面按 `s`，選**隧道服務 → Cloudflare**。如果是新 Tunnel，在 [Cloudflare 後台](https://developers.cloudflare.com/tunnel/get-started/)選 **Networking → Tunnels → Create Tunnel**。到了 **Install and Run**，把含有 token 的指令（手動執行或安裝服務的指令）貼進 CatDesk，也可以只貼 token。按 Enter 後，CatDesk 會擷取 token 並先建立暫時連線。不要執行複製的指令。
3. 等 Cloudflare 後台偵測到連線，按 **Continue**。在 **Networking → Tunnels** 點進那條 Tunnel，從 **Routes** 頁籤選 **Add route → Published application**。**Subdomain** 建議填專用的子網域（如 `catdesk`），**Domain** 選你的網域，**Path** 留空。**Service URL** 填 `http://127.0.0.1:3200`，末尾不加 `/`，再按 **Add route**。
4. 回 CatDesk 填 **Full hostname**，按 Enter 儲存。CatDesk 會關閉設定時的暫時連線。如果之前已經存過 token 和網域，可以留空保留原 token，直接進入網域設定。
5. 按 Esc 回啟動畫面，照常啟動 CatDesk，不要設定 `PORT`。等畫面顯示 MCP Server URL，把完整網址填進 ChatGPT，驗證方式選 `None`。如果原本用 ngrok，請更新 Connector 的網址或新增一個。

請勿分享 Tunnel token 或完整的 MCP 網址。Token 是給 `cloudflared` 用的，不是 ChatGPT 的登入憑證。此模式只支援有固定網域的 Tunnel，不支援 Quick Tunnel 或 Cloudflare Access。

# 單一 connector 的多 workspace

CatDesk 可以讓多個本機 workspace 共用同一個 ChatGPT connector，不需要每個專案各自建立隧道和 Connector。

先在第一個專案正常啟動 CatDesk：

```bash
cd ~/ProjectA
catdesk
```

第一個指令會啟動**獨立的背景 Router 程序**，在 `3200` 連接埠管理公開 Connector 和選用的隧道。前景 CatDesk 本身則是工作區 Worker，使用 `3201`–`3299` 中的連接埠。接著在另一個專案再次啟動：

```bash
cd ~/ProjectB
catdesk
```

新的前景 CatDesk 同樣作為工作區 Worker，使用 `3201`–`3299` 中的可用連接埠，不再建立第二條隧道或 Connector。

CatDesk 要求 `tools/call` 帶有 `_meta["openai/session"]`，作為匿名對話識別碼；Router 的 `tools/list` 不需要 Session ID，也不查詢正在執行的 Worker；首次探索時會啟動 `chrome-devtools-mcp`，取得實際瀏覽器工具 schema，並於 Router 程序內快取成功的探索結果，連同 CatDesk 電腦工具一起公開。若探索失敗，會回傳 `DevToolsDiscoveryUnavailable`，下次呼叫 `tools/list` 時可以重新嘗試。若目前只有一個 live workspace，新 Session 會直接綁定該 Workspace，而且同一個 Workspace 可以同時服務多個 Session；若同時有多個 live workspace，CatDesk 會暫停第一次工具呼叫，並在 TUI 要求使用者選擇要綁定的 Workspace。綁定後，每個 Session 都必須先成功呼叫 `catdesk_instruction`，才能使用其他工具。選到的 Worker 會回傳該 Workspace 啟用的工具名稱，Connector 的全域 `tools/list` 維持不變。重新綁定時，Session 必須重新讀取說明。後續工具呼叫會維持在選定的 Workspace，不會自動遷移 Session。如果綁定的 Worker 不支援某項工具，就由該 Worker 回傳錯誤。CatDesk 會把本機 workspace/session 對應關係存在 `~/.catdesk/workspace_id.toml`。

因此 Project A 與 Project B 仍各自保有 CatDesk 原本的 workspace path guard，但只需要一個公開 connector。重新啟動某個 Workspace 裡的 CatDesk 會清除該 Workspace 原有的 Session 綁定，這些對話會在下一次工具呼叫時重新決定 Workspace。獨立的背景 Router（連接埠 `3200`）會在還有 Worker 註冊時持續運作；Router 停止時，Worker 會嘗試重新啟動它。當其他 CatDesk 工作區仍在執行時，不能修改 MCP slug、隧道服務或網域；請先退出其他工作區，再於啟動服務前修改連接器設定。Connector 和其他全域偏好仍共用 `~/.catdesk/config.toml`。控制範圍和工具權限不會儲存；每個 Worker 維持本次啟動所選的模式。

# 技術架構

| 項目 | 技術 |
| --- | --- |
| Core | Rust |
| MCP server | 自行實作（不使用 SDK） |
| MCP protocolVersion | `2026-07-28` |
| Server | Axum + Tokio |
| TUI | Ratatui |
| 隧道 | ngrok 或 Cloudflare Tunnel |
| 瀏覽器控制 | chrome-devtools-mcp |
| Widget | HTML + JavaScript |
| 發布 | npm |

# 工具

「讀寫」提供 10 個本機工具（開啟 Library handoff 後是 11 個），「唯讀」提供 3 個（開啟後是 4 個）。

`multi-tools` 模式提供以下工具：

| 工具                    | 類型  | 功能                                                                     |
| ----------------------- | ----- | ------------------------------------------------------------------------ |
| `catdesk_instruction`   | 指南  | 回傳 CatDesk 使用說明並顯示 Binagotchy                                  |
| `read`                  | 讀取  | 讀取 workspace 裡的一個或多個文字檔                                     |
| `search`                | 讀取  | 使用 `rg`、`grep` 或內建搜尋功能搜尋 workspace 內容                      |
| `write`                 | 寫入  | 建立或覆寫檔案                                                           |
| `edit`                  | 寫入  | 以檢查條件保護的方式套用 replace/range 編輯，整批操作會一次完成             |
| `create_handoff`        | 讀取  | 選用：產生這個 workspace 專用的 Library handoff，不會修改 workspace        |
| `delete`                | 寫入  | 刪除檔案或目錄                                                           |
| `run_command`           | Shell | 執行短時間的 Shell 指令並等待完成                                        |
| `start_command`         | Job   | 啟動長時間執行的指令，立即回傳 job ID                                    |
| `poll_command`          | Job   | 讀取背景指令的新輸出與目前狀態                                           |
| `cancel_command`        | Job   | 停止背景指令以及它啟動的子程序                                           |

長時間執行的指令不會綁在單次 MCP HTTP request 上。像是 build、編譯、安裝 dependency、跑大型 test suite 或啟動 development server，都應該用 `start_command`，再拿回傳的 cursor 呼叫 `poll_command`。每次 poll 回傳的內容有大小上限；如果 `hasMoreOutput` 是 true，就算 job 已經結束，也要繼續用 `nextCursor` 往後讀，直到剩餘輸出全部讀完。`run_command` 則適合很快就會跑完的指令，timeout 上限是 120 秒。

如果有開啟瀏覽器模式，CatDesk 還會提供額外的 browser/devtools 工具。這些工具是由 browser bridge 提供，所以實際有哪些工具會依你的環境而定。

`search` 會優先用 `rg`；找不到時改用 `grep`，最後才用 CatDesk 內建的搜尋功能。不裝 ripgrep 也能用，但裝了之後搜尋速度和行為會比較理想。

# Context window

根據[這篇文章](<https://help.openai.com/en/articles/11909943-gpt-53-and-gpt-54-in-chatgpt#:~:text=Thinking%20(GPT%E2%80%915.4%20Thinking)>)和[這段程式碼](https://github.com/openai/codex/blob/main/codex-rs/models-manager/src/model_info.rs#L85)，ChatGPT Web 和 Codex 的 context window 不一樣。

| 方案 | CatDesk + ChatGPT Web（in + out = 總和） | Codex CLI（總和）       |
| ---- | ---------------------------------------- | ----------------------- |
| Plus | 128K + 128K = 256K                       | 258K（1M experimental） |
| Pro  | 272K + 128K = 400K                       | 258K（1M experimental） |

# FAQ

## 可以把紅色 CSP 按鈕關掉嗎？

<table align="center">
  <tr>
    <td align="center">
      <img src="docs/images/csp_button.png" alt="The red CSP button shown in tool calls" height="96"><br>
      <em>紅色 CSP 按鈕</em>
    </td>
    <td align="center">
      <img src="docs/images/enforce_csp.png" alt="Advanced connector settings with Enforce CSP in developer mode" height="96"><br>
      <em>Advanced connector settings 裡的 <code>Enforce CSP in developer mode</code></em>
    </td>
  </tr>
</table>

可以。打開 [Advanced connector settings](https://chatgpt.com/#settings/Connectors/Advanced)，啟用 `Enforce CSP in developer mode` 就會把那顆紅色按鈕拿掉。CatDesk 會自動把目前的公開隧道網域加進 widget 的 CSP，所以開啟 CSP enforcement 後，widget 應該還是能正常使用。

## 明明已經連過了，為什麼還一直叫我 Connect？

目前看不出 connector 會在什麼情況下重新要求 `Connect`。可以確定跟 tool call 次數無關，但真正的觸發原因我們也不知道。

<table align="center">
  <tr>
    <td align="center">
      <img src="docs/images/connect1.png" alt="Connector asks to connect again" width="700"><br>
      <em>Connector 又要求重新連線</em>
    </td>
    <td align="center">
      <img src="docs/images/connect2.png" alt="Connector asks to connect again (After you click Continue)" width="700"><br>
      <em>點 Continue 之後又要求重新連線</em>
    </td>
  </tr>
</table>

看起來這是 ChatGPT 的 bug，而且現在已經修好了 🥳。

## CatDesk 可以用在其他 App 嗎？

理論上可以。只要 App 支援自訂遠端 MCP server，CatDesk 都有機會能用，包括 Claude。（不過我們不太覺得會有人拿 CatDesk 配 Claude，因為 Claude Chat mode 和 Claude Code 共用同一份使用額度。）

CatDesk 主要還是針對 ChatGPT Chat 和它的 Custom Connector 流程開發。（這個功能先被改名成 _Apps_，後來又改成 _Plugins_；但為了避免和一般的 _Application_ 搞混，我們還是比較習慣叫它 _Connector_。）CatDesk 的主要開發和測試環境都是 ChatGPT Chat，所以放到其他 App 上不一定會一樣順。

## Input/output token 怎麼算？

CatDesk 拿不到 ChatGPT Web 官方的 token usage，所以是自己在本機用 `o200k_base` 估算。它和 GPT-5.5 類模型使用的是同一個 tokenizer family，因此數字可以拿來參考，但終究只是估算值。

| 欄位           | 符號 | 代表什麼                     | 價格                           |
| -------------- | ---- | ---------------------------- | ------------------------------ |
| `inputTokens`  | `↓`  | Tool input ≈ LLM output      | ≈ `$30.00 / 1M` output tokens  |
| `outputTokens` | `↑`  | Tool output ≈ LLM input      | ≈ `$5.00 / 1M` input tokens    |
| `totalTokens`  | `Σ`  | `inputTokens + outputTokens` | `input price + output price`   |

CatDesk 不會把這些算進去：

- 完整的 ChatGPT 對話內容
- 隱藏的 prompt 或 reasoning token
- OpenAI 內部使用的其他 token

載入動畫是純視覺效果。ChatGPT 網頁版不會把 MCP tool 的部分 input/output 即時串流到 CatDesk，所以 widget 會先自己放動畫，等真正的 tool result 回來後，再顯示最後的估算值。

## Workspace 是什麼？

Workspace 就是 CatDesk 可以操作的根目錄。

預設是你啟動 CatDesk 時所在的目錄，也可以用 `WORKSPACE_ROOT` 指定其他位置。

所有檔案工具都會以這個目錄為基準；超出 workspace 的路徑會直接被拒絕。

## AGENTS.md 要放哪裡？

可以放這 3 個地方：

1. Workspace root
2. `~/.catdesk/AGENTS.md`
3. `~/.codex/AGENTS.md`

CatDesk 會照這個順序找 `AGENTS.md`。每次呼叫 `catdesk_instruction` 都會重新檢查，你也可以手動指定要用哪一份。

<p align="center">
  <img src="docs/images/set_agents_md.png" alt="Set AGENTS.md manually" width="500"><br>
  <em>手動指定 AGENTS.md</em>
</p>

## Widget 一片空白怎麼辦？

<p align="center">
  <img src="docs/images/blank_widget.png" alt="Empty widget/function call" width="500"><br>
  <em>空白的 widget/function call</em>
</p>

1. 直接重新整理頁面，再重新連接 connector。
2. 停止這次回覆，重新送一次訊息。

這是 ChatGPT 端的 bug，我們這邊沒辦法修，改 CatDesk 的程式碼也不會有用。這個 bug 可能是在 4 月 15 日左右出現的。

# 安全性

> [!CAUTION]
> **絕對不要**把 `MCP Server URL` 分享給任何人。任何拿到這個 URL 的人，都可能存取你的電腦。

這個 URL 由三個部分組成：

| 部分         | 範例                          | 用途                           |
| ------------ | ----------------------------- | ------------------------------ |
| Public URL   | `https://xxxx.ngrok-free.dev` | 你的 ngrok 或 Cloudflare 網域  |
| Random path  | `/Ab3kL9xQ2pTm7VhC`           | 第一次啟動時隨機產生的路徑     |
| MCP endpoint | `/mcp`                        | MCP 實際使用的 endpoint        |

完整 URL 會長這樣：

```text
https://xxxx.ngrok-free.dev/Ab3kL9xQ2pTm7VhC/mcp
```

網域和隨機路徑會儲存在 `~/.catdesk/config.toml`。只要完整網址不變，重啟 CatDesk 後就能沿用同一個 Connector。

# 關於 Binagotchy

<p align="center">
  <img src="docs/images/binagotchy.gif" alt="Binagotchy!" width="500"><br>
  <em>Binagotchy!</em>
</p>

是一隻可愛的鯊貓！其實 Binagotchy 比 CatDesk 更早做好，只是後來我們決定把它一起放進這個專案。

CatDesk 每次啟動時預設都會隨機產生一隻 Binagotchy。有看到喜歡的可以直接在啟動畫面設為夥伴。所有產生過的 Binagotchy 都會自動存到 `~/.catdesk/binagotchy`，也可以匯出成 `.png` 或 `.gif`，想用在哪都行。CatDesk 和 Binagotchy 都是 MIT License。另外，Binagotchy 完全是用腳本生成的，並沒有用到任何 text-to-image 或 diffusion model。
