# 小猪 WordTTS MCP 接入

## 连接

本机 Agent 可以启动安装包里的后端程序，参数为 `--mcp-stdio`。macOS 安装到「应用程序」后可使用以下配置。

```json
{
  "mcpServers": {
    "wordtts": {
      "command": "/Applications/小猪 WordTTS.app/Contents/MacOS/wordtts-server",
      "args": ["--mcp-stdio"]
    }
  }
}
```

- Windows 选择桌面程序旁的 `wordtts-server.exe`。Linux 使用解包后与桌面程序同目录的 `wordtts-server`。源码构建使用 `target/debug/wordtts-server` 的绝对路径。
- 首次调用业务工具时，stdio 会连接或启动单个共享后端。Agent 关闭后，已在后端启动的生成或录入任务可以继续执行。
- 桌面端和 Agent 使用同一个 `WORDTTS_DATA_DIR` 即可共享任务。没有设置时，两者都使用本机应用数据目录。

HTTP 客户端使用 Streamable HTTP。打开应用或运行普通模式的后端，然后用同一个可执行文件查询连接信息。

```sh
./target/debug/wordtts-server --mcp-info
```

把返回的 `http.url` 填入客户端，并从 `http.endpoint_file` 读取 `token`，作为 HTTP 请求头 `Authorization: Bearer <token>`。该文件可控制当前后端任务，应保留在本机。后端重启后重新读取地址和令牌。HTTP 默认监听 `127.0.0.1`，支持当前 MCP 版本和采用 `initialize` 握手的客户端。 [MCP 传输规范](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports)

## 上传到交付

1. 用 `wordtts_import_document` 上传 DOCX 或 XLSX。返回的 `job.job_id` 用于后续调用。用 `wordtts_get_job` 查询当前任务版本、段落、音频和可录入类型 `entry_kind`。打开 `include_review` 可以读取解析后的教材或试题结构。
2. 用 `wordtts_list_voices` 查询音色。如果 `needs_sync` 为 `true`，先用 `wordtts_refresh_voices` 加载讯飞目录。需要指定角色或音色时，把修改后的 `settings` 传给 `wordtts_start_workflow` 或先用 `wordtts_save_voice_settings` 保存。省略 `segment_ids` 时沿用当前文稿选择。
3. 用 `wordtts_start_workflow` 启动任务，传入 `job_id`、最新的 `expected_version`、本次启动的唯一 UUID `request_id` 和 `goal`。选择 `audio` 生成可验收的 MP3，选择 `platform` 还会验收音频、配置目标并提交到乐学平台。词表的 `entry_kind` 为 `null`，使用 `audio`。
4. 每隔约一秒调用 `wordtts_get_status`。如果 `generation_progress.speech_login` 有值，请在本机浏览器完成讯飞验证。乐学目录同步和平台录入也可能需要在浏览器登录。
5. 自动流程返回 `waiting` 时，按 `workflow.run.message` 补齐音色或目标信息。使用 `wordtts_get_platform_catalog` 查看教材、地区和试卷模板，再用 `wordtts_save_input_draft` 保存目标。生成失败详情可以在 `wordtts_get_job` 的 `job.error` 中查看。解决问题后，用新 `request_id` 从当前版本继续。重发同一次启动或保存请求时沿用原 `request_id`。
6. 音频流程以 `workflow.run.status=completed` 为完成。自动录入还要验证 `system_input.status=succeeded`，可用 `wordtts_get_input` 查每个单元的回执、平台记录编号和核验时间。

本机上传使用绝对文件路径。

```json
{"document":{"source":"file","path":"/absolute/path/课文.docx"}}
```

两种连接都接受 Base64 文件内容，例如 `{"document":{"source":"base64","filename":"课文.docx","data":"<标准 Base64>"}}`。内联内容解码后上限为 16 MiB。较大的文件可通过 stdio 路径上传，沿用后端的文档和录音限额。

如已有录音，用 `wordtts_import_recordings` 上传 ZIP，`archive` 使用与 `document` 相同的文件参数。通过 `wordtts_get_recording_import` 观察匹配和发布。批次完成后读取最新任务版本。

用 `wordtts_download_audio` 获取音频。指定 `segment_id` 下载单段 MP3，省略它下载交付 ZIP。stdio 可提供新的绝对文件路径 `destination` 来保存完整文件。MCP 消息下载返回 `data`、`generation` 和 `next_offset`，逐块解码并按顺序拼接。后续调用使用原 `generation` 与上一次的 `next_offset`，直至 offset 为 `null`。HTTP 客户端也可以用同一令牌直接 GET 返回的 `api_path` 来流式下载。

## 审核后录入

1. 先完成 `audio` 工作流并核对 MP3，然后用任务的最新版本调用 `wordtts_accept_audio`。
2. 课文可用 `wordtts_get_textbook_draft` 取得每条记录的 `unit_id`、名称和形式。教材分类与课时使用目录里的标签。试卷用 `wordtts_get_platform_catalog` 的 `paper_options` 和 `paper_templates` 查地区、学段、年级、类别和模板，用目录给出的 ID 与标签填配置。
3. 用 `wordtts_prepare_input` 保存计划。传入验收后的 `expected_version` 和 `target`，其中 `kind` 为 `textbook` 或 `paper`，`config` 字段由工具的输入结构说明。想修改已经保存的计划时，同时传入最新的 `expected_input_version`。
4. 核对计划后，用录入计划的当前版本 `expected_input_version` 调用 `wordtts_run_input`，轮询 `wordtts_get_input`。出现 `needs_reconcile` 时先用 `wordtts_lookup_input_record` 查询，再用 `wordtts_reconcile_input` 保存核对结果。确认已有记录时填记录编号，确认未提交时可重试，发现原平台草稿时可指定编号接续。
5. 停止自动流程用 `wordtts_stop_workflow` 和当前 `run_id`。停止手动录入用 `wordtts_cancel_input` 和最新录入版本。继续前根据单元状态和回执确认剩余工作。

任务版本与录入版本各自更新。`conflict` 时先重新查询对应状态。上传文档会创建新任务，调用中断时可先从 `wordtts_list_jobs` 检查是否已经创建。工具错误以 `isError` 和结构化的 `code`、`message` 返回。
