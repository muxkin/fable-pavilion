# 适配器插件与开发

纯 Rust 桌面适配器（`desktop/native`）将通用网关能力（配对、Noise 加密、操作去重、同步、附件授权传输）与具体 Agent 产品的连接逻辑解耦。每个 Agent 实例运行在独立的插件子进程中，拥有隔离的配置、凭据与私有状态目录，支持按实例在线升级与回滚。

## 一、官方内置插件

桌面安装包默认附带三款纯 Rust 官方插件，首次启动时自动校验清单、SHA-256 摘要与 SDK 握手并登记到本地私有注册表：

| 插件标识 | 对应产品 | 说明与配置要点 |
| --- | --- | --- |
| `@agent-remote/adapter-codex` | Codex | 默认实例 ID 为 `codex-local`，自动发现本机状态目录与桌面连接；支持多实例配置（分别指定 `home`、`socket`、`appTools`、`cli`）。支持历史、实时控制、长期目标、模型/权限/技能/插件、审批、提问、计划确认、用量查询及 Codex Voice。 |
| `@agent-remote/adapter-dsh` | DSH Web | 连接已运行的 DSH Web 实例（配置 `url` 与访问 token 环境变量引用 `secrets.token`）。支持历史、实时流与思考过程/活动状态、新建（含附件与技能）/改名、项目归属、工具活动摘要与回复复制、审批、同步/补答提问、预设、权限、计划、目标管理、工作区文件引用、技能、反馈与 ZIP 日志导出。 |
| `@agent-remote/adapter-antigravity` | Antigravity | 本机数据目录（默认 `~/.gemini/antigravity`）含 `daemon` 时自动发现为 `antigravity-local`。支持项目与会话同步、超大历史分页、结构化工具步骤与代码 Diff、实时活动状态与回复复制、新建（含图片附件、技能与已启用插件）/改名/中断/队列/追加、下一轮模型选择、单选/多选/手填提问、单次命令与文件修改审批、图片与引用文件下载、工作区文件引用、脱敏 JSON 日志导出及模型组额度查询。 |
| `@agent-remote/plugin-terminal` | 终端（默认禁用） | 桌面适配器内置终端插件，默认关闭，可在网页端「我的 → 设置 → 插件管理」或桌面本机设置页「插件」标签开启。Linux/macOS 使用 POSIX PTY，Windows 使用原生 ConPTY（支持 PowerShell 7 / Windows PowerShell / CMD / Git Bash / WSL）。支持多标签会话、lrzsz（ZMODEM `rz`/`sz`）、trzsz（`trz`/`tsz`）、内联图片（Sixel / iTerm2 OSC 1337 / Kitty Graphics）、剪贴板粘贴与拖拽上传图片/文件、OSC 52 剪贴板、OSC 7 工作目录跟踪以及可选的 X11 / Wayland / 本机回环端口转发。 |

> **运行原则**：插件只连接本机已运行或已存在的 Agent 实例，不负责启动或关闭原 Agent 进程；单实例异常或版本不兼容不会影响同一网关上的其他实例。插件以本机受信任代码运行，进程隔离提供故障遏制而非不可信代码沙箱。

## 二、实例配置（`instances.json`）

适配器读取原生状态目录中的 `instances.json`（或通过 `POCKET_ADAPTERS_FILE` 指定绝对路径）：

```json
[
  {
    "id": "codex-secondary",
    "name": "第二个 Codex",
    "plugin": "@agent-remote/adapter-codex",
    "version": "0.3.73",
    "config": {
      "home": "/absolute/path/to/codex-home",
      "socket": "/absolute/path/to/codex.sock",
      "appTools": "/absolute/path/to/app-tools.sock",
      "controlMode": "auto"
    },
    "secrets": {}
  },
  {
    "id": "dsh-one",
    "name": "我的 DSH",
    "plugin": "@agent-remote/adapter-dsh",
    "version": "0.3.73",
    "config": { "url": "http://127.0.0.1:3080" },
    "secrets": { "token": "DSH_ONE_TOKEN" }
  },
  {
    "id": "antigravity-local",
    "name": "Antigravity",
    "plugin": "@agent-remote/adapter-antigravity",
    "version": "0.3.73",
    "config": { "home": "/absolute/path/to/antigravity" },
    "secrets": {}
  },
  {
    "id": "my-agent",
    "name": "自定义 Agent",
    "plugin": "my-agent-adapter",
    "version": "1.0.0",
    "config": {},
    "secrets": {}
  }
]
```

- `secrets` 中的键指向环境变量名；解析后的真实凭据仅注入该实例的初始化消息，不会写入公开描述或注册表，也不会泄露给其他实例。
- 实例支持可选布尔字段 `enabled`（默认 `true`），可在网页端「我的 → 设置 → 插件管理」或桌面适配器本机设置页「插件」标签直接新增、编辑、启停、删除或回滚实例，也可在桌面本机设置页直接安装本地原生插件目录。
- 内置终端插件的开关与配置独立持久化于状态目录的 `plugin-settings.json`（默认 `terminal.enabled = false`）。
- 已绑定实例的版本以本地私有注册表为准，修改 JSON 中的 `version` 不会暗中升级。

## 三、安装、在线升级与回滚

将当前平台的自包含插件可执行文件与清单文件 `adapter.json` 放在同一目录即可安装。

`adapter.json` 必须包含：
- `sdk`: `1`
- `name`: 插件包名
- `version`: 确切语义化版本号（同名同版本不可覆盖）
- `product`: 产品标识（或对象存储插件的 `"object-storage"`）
- `stateVersion`: 正整数，标识实例私有状态目录的数据格式版本
- `entry`: 可执行入口文件名（Windows 含 `.exe`）
- `sha256`: 入口文件的十六进制 SHA-256 摘要

管理命令：

```bash
# 安装本地插件目录（校验摘要与 SDK 握手）
agent-space-native --adapter install /absolute/path/plugin-directory

# 查看已安装插件与实例绑定
agent-space-native --adapter list

# 按实例在线升级（要求插件名、product 与 stateVersion 一致）
agent-space-native --adapter upgrade my-agent my-agent-adapter@1.1.0

# 回滚至上一个已绑定的兼容版本
agent-space-native --adapter rollback my-agent

# 查询异步排队切换请求的结果
agent-space-native --adapter result <REQUEST_ID>
```

切换过程会暂缓目标实例的新写请求、等待在途操作持久化落盘后再交接进程；若目标版本初始化失败，会自动保留原绑定并恢复旧进程。

## 四、原生插件协议

原生 SDK 通过标准输入/输出传递带 `Content-Length` 帧头的 **JSON-RPC 2.0** 消息（日志请写入 `stderr` 以免破坏帧结构）。请求在 `params.generation` 中携带进程代次，响应需在顶层回显 `generation` 与 `id`。

| 方法 / 通知 | 方向 | 职责 |
| --- | --- | --- |
| `adapter/check` | 宿主 → 插件 | 握手校验，返回 `{ "sdk": 1 }`。 |
| `adapter/initialize` | 宿主 → 插件 | 传入 `id`、`name`、`config`、`stateDirectory`、`readOnly`、`packageVersion`，返回 `{ "sdk": 1, "watchLifecycle"?: true }`。 |
| `adapter/status` | 宿主 → 插件 | 返回实例公开信息、能力声明与连接状态 `{ info, status }`。 |
| `adapter/read` | 宿主 → 插件 | 执行共享只读查询（项目、会话列表、历史分页、模型/技能目录等）。 |
| `adapter/view` | 宿主 → 插件 | 返回当前订阅会话的归一化快照 `{ thread, messages, observations, streamed?, imageLimits?, continuedQuestions? }`。 |
| `adapter/unwatch` | 宿主 → 插件 | 当插件声明 `watchLifecycle: true` 时，通知释放对应 `watchId` 的本机订阅资源。 |
| `adapter/write` | 宿主 → 插件 | 执行写操作（携带会话 ID、稳定 `requestId` 与动作），返回 `{ state, turnId?, resultThreadId? }`。不确定结果时不得静默重发。 |
| `adapter/threadCreated` | 插件 → 宿主（通知） | 新建会话时在最终响应前尽早回报 `{ requestId, threadId }`，确保后续步骤中断时仍可找回会话。 |
| `adapter/media` / `adapter/export` | 宿主 → 插件 | 返回位于实例目录内的 `{ path, name, temporary?: true }`，由网关负责加密流式传输并在标记 `temporary` 时清理。 |

完整的最小可运行原生插件示例见 `desktop/native/examples/native-plugin-fixture.rs`。

### Codex 历史会话发送

插件管理页通过官方 Codex 插件的 `codex/refresh` 请求查询默认实例及命名实例的连接状态。传入 `checkConnection: true` 时，插件检查当前可用的桌面 IPC、桌面工具或共享 App Server，返回 `{ connected }`。会话能否发送消息，仍由该会话的实时能力决定。

#### Linux 桌面工具代发与会话权限

以下结论来自 Linux 版 ChatGPT Desktop 26.1209.22210、内置 Codex 0.177.1 和隔离的本地模拟模型。测试使用桌面实际执行回合的 `turn_context` 核对权限。适配器在临时 Codex 主目录创建空会话，验证具名权限能跨进程保存和读回。只有探测通过且桌面支持代发时才开放预设。

`send_message_to_thread` 只接受 `threadId`、`hostId`、`prompt`、`model` 和 `thinking`。追加 `permissions` 和 `approvalPolicy` 会触发参数校验失败，未生成新回合。`read_thread` 可以判断桌面加载状态，但无法读取输入框权限。桌面自身修改权限时，由持有会话的 App Server 执行 `thread/settings/update`。

| 桌面状态 | 已验证的权限行为 |
| --- | --- |
| 新建且尚无回合 | 用 `thread/start` 指定现有项目 ID，再用 `thread/name/set` 持久化空会话。只在创建时指定工作区或完全访问，桌面首轮均回到测试环境的只读默认值。在释放会话前另行调用 `thread/settings/update` 保存具名配置后，只读、工作区和完全访问均可在首轮生效。项目 ID 保留，历史中只有一个回合。 |
| 已有历史且为 `notLoaded` | 在同一 Codex 主目录下，独立 App Server 成功恢复会话后，可以用 `thread/settings/update` 保存具名 `permissions`、`approvalPolicy` 和 `approvalsReviewer`。释放写入权并用新连接复核后，桌面连续两次代发均沿用新设置。只读与工作区、工作区与完全访问两个方向的切换均已验证。 |
| 桌面已加载且为 `idle` | 独立 App Server 更新时找不到会话，恢复时遇到已有写入方。它调用 `thread/unsubscribe` 只会得到自身的 `notLoaded`，桌面仍持有会话。需要由桌面本身或连接同一持有方的原生接口修改。 |

权限预设会影响后续回合。用旧式 `sandboxPolicy` 代替具名配置时，审批策略可以保留，但工作区沙箱在桌面恢复后回到了测试环境的只读默认值。每次显式写入后，适配器等待写入进程退出，用新连接复核 `thread/resume` 返回的 `activePermissionProfile.id`、`sandbox.type`、`approvalPolicy` 和 `approvalsReviewer`。独立连接复核与桌面代发分属两次操作，期间可能有其他客户端修改设置，不能据此保证下一条消息的权限。

`controls.permissionPreset` 表示可设置持久化预设。代发通道只在本机会话可发送且状态为 `notLoaded` 时提供此操作。预设路径不会为读取权限而恢复未加载的会话。当前订阅内，已保存的预设在发送前再次复核。复核失败时停止发送，桌面加载后清除预设显示并使旧请求失效。重新连接后未核对的权限显示为未知。此能力不开放审批、目标管理或中断。

选择预设创建会话时，适配器先按项目及工作目录保存空会话，将新 ID 记入操作记录，再由插件确认会话为空、写入并复核权限，最后调用桌面代发工具一次。任何阶段结果不明确时保留操作记录，不自动换通道或重发。未选预设时仍由桌面 `create_thread` 一次提交。

#### Linux 已加载会话的代发权限

在可信电脑上保存工作并完全退出 ChatGPT，使用适配器的「以会话权限控制启动 ChatGPT」菜单或下面的命令。桌面进程仅在启动时继承调试管道，已运行的实例无法接收这对文件描述符。常规启动不启用该功能。启动器会随桌面运行，请保持它运行至退出 ChatGPT。

```sh
# Linux 系统安装
/usr/lib/agent-space-native/official-plugins/codex/agent-space-adapter-codex --launch-permission-desktop

# 便携版目录内
./official-plugins/codex/agent-space-adapter-codex --launch-permission-desktop
```

- 仅适用于 `auto` 或 `delegated` 已选用桌面工具代发的本机会话。保留桌面的 App Server 连接，消息仍用 `send_message_to_thread` 发送。原生 IPC 和共享服务使用各自的权限路径。
- 启动器持有 Chromium 调试管道。该管道具有桌面调试能力，仅在本机使用，不监听 TCP 端口。插件和启动器通过 Linux 抽象 Unix 套接字交换固定格式的会话权限请求，按桌面工具对端进程和 Codex 主目录定位，双方核对用户和插件可执行文件。更新替换插件后，旧启动器无法与新插件配对。请在方便退出桌面时用新菜单重新启动。
- 菜单仅允许切换到只读和工作区内修改。若确需允许切换到完全访问，可由本机用户在上述命令后追加 `--allow-full-access`。这将允许有写权限的远端为目标会话关闭沙箱和逐次审批。该开关只限制这条管道的修改请求，不会降低已有权限，也不改变其他控制通道。
- 启动器要求唯一桌面主窗口和唯一桌面服务。先通过桌面自身的 `thread/loaded/list` 确认会话已加载，再通过 `thread/resume`（`excludeTurns: true`）读取权限。`controls.permissionBridge` 表示读回成功，`bridgeFullAccess` 表示本次启动允许选择完全访问。无法确认时回到桌面管理。桌面内部接口可能随版本变化。
- 写入前重新核对会话、连接版本、授权和权限状态，调用 `thread/settings/update` 后核对回复、`thread/settings/updated` 通知和再次读回的设置。结果不明时不自动重试。代发前再次核对快照，检查和发送之间仍有并发修改的可能。该设置影响后续代发，桌面输入框手动发送时可以另选权限。
- Linux ChatGPT Desktop 26.1209.22210 的隔离测试中，前台保持会话 A，Rust 插件修改后台会话 B 并代发。B 的实际回合依次记录工作区可写、只读、工作区可写。在第三轮执行中切到只读，第三轮仍使用工作区权限，第四轮执行时为只读。旧权限版本和菜单启动下切到完全访问的请求均被拒绝。使用另一份插件可执行文件时仍可代发，但无法修改已加载会话的权限。

#### Linux 桌面原生队列的能力边界

下列行为来自 Linux 版 ChatGPT Desktop 26.1209.22210、内置 Codex 0.177.1 和本地模拟模型的隔离验证。它们描述上游接口的能力。当前适配器没有把此队列用作自动发送通道。

桌面通过私有 stdio 持有会话时，同一用户、同一 `CODEX_HOME` 的另一个 App Server 可以向已持久化的本机会话提交 `thread/queue/add`。提交端无须 `thread/resume`。本地桌面识别 `codex://threads/wake/<会话 UUID>`，会检查队列并在有待处理消息时恢复目标会话。该链接是版本相关的实现细节，升级后应重新验证。链接只携带会话 ID，正文和附件走队列。

| 操作 | 可验证的结果 |
| --- | --- |
| 投递 | `queuedSubmission.id` 标识队列项。没有进程加载会话时，消息可以一直留在队列中。唤醒命令退出也不能证明已执行。 |
| 追踪 | 用 `clientUserMessageId` 关联队列项及历史中用户消息的 `clientId`。区分等待、进入回合和回合完成。跨进程读取到的 `notLoaded` 只反映查询端。 |
| 重试 | 同一个 `clientUserMessageId` 重复入队会生成多个队列项。回执不明时先核对队列和历史，不能直接重发或切换为工具代发。 |
| 排队 | 忙碌时等待当前回合结束。待处理项支持 `thread/queue/list`、`update`、`delete`、`reorder`。这些 ID 与桌面跟随 IPC 的队列记录不可混用。 |
| 实时控制 | 投递端不能据此开启权限修改、审批、插话或中断。独立进程调用 `thread/settings/update`、`turn/steer` 和 `turn/interrupt` 时找不到目标会话，尝试恢复已有写入方的会话也会被拒绝。 |

新会话需要先有持久化记录。仅用 `thread/start` 传入有效的 `projectId` 后就关闭创建端，另一个进程可能收到 `no rollout found`。在隔离测试中，创建端调用 `thread/name/set` 保存标题并退出后，投递端能找到空会话，桌面执行首条消息后仍保留原项目 ID。项目归属在创建时指定，无须事后重新分配。

队列提交参数不含模型、推理强度或权限覆盖。桌面恢复会话时可能使用自己的设置。创建端返回的模型和审批策略与桌面实际执行值可能不同，不能用创建回执或历史权限填充实时控件。

### Codex 会话控制模式

在各实例的 `config.controlMode` 中指定模式。默认实例还可用 `POCKET_NATIVE_CODEX_CONTROL_MODE` 覆盖该配置。未配置时使用 `auto`，不接受未知值。切换配置后重启适配器。远程消息不能改变模式。

| 模式 | 已有会话 | 新会话 |
| --- | --- | --- |
| `auto` | 优先按 `desktop` 规则连接。没有确认原生会话时，桌面同时提供 `read_thread` 和 `send_message_to_thread` 才能代发 | 具备代发能力且桌面提供 `list_projects` 与 `create_thread` 时，按 `delegated` 规则新建 |
| `desktop` | 使用桌面 IPC 跟随会话持有者。IPC 不可用时，只有桌面 `read_thread` 确认本机目标处于 `active` 或 `idle`，并且共享 App Server 的 `thread/loaded/list` 包含同一 ID，才尝试加入。核对 `thread/resume` 响应后，通过同一连接处理输入、设置、实时事件和审批 | 在 Codex 桌面新建。工作台不会用工具代发首条消息 |
| `shared` | 信任本机所选 Codex 主目录的共享 App Server。只加入该服务已加载且本机历史可见的会话。无需桌面工具确认，桌面未运行时也可能控制该服务中的会话 | 在连接同一服务的桌面新建并打开 |
| `delegated` | 通过桌面 `send_message_to_thread` 代发，支持文本和文件引用。消息可能带有 ChatGPT 来源标签。通过能力探测后，可为桌面未加载的会话保存权限预设 | 默认使用 `create_thread`。显式选择权限时先保存空会话和预设，复核后由桌面代发首条消息 |
| `standalone` | 桌面报告 `notLoaded` 时，发送前复核状态并启动内置 `codex app-server --listen stdio://`。写锁冲突、连接失败或指定权限未获确认时拒绝发送 | 独立创建空会话，再提交原生首条输入。支持技能、插件、自定义目录和原生图片。桌面侧栏可能显示未分类 |

自动模式按会话选择通道。代发时，内置 App Server 仅短时处理能力探测、建档和权限预设，消息由桌面执行。桌面已加载的代发会话默认在桌面修改权限。Linux 上显式启用权限管道后，也可通过工作台修改。原生连接恢复时重新确认会话，旧连接的请求不会在新连接上重发。显式选择 `desktop` 或 `shared` 时，原生连接不可用就只读。独立模式遇到已加载的桌面会话时也只提供查看。数据库中的历史权限不代表桌面输入框的当前选择。

#### Linux 共享服务接入

共享连接在桌面启动时建立。Linux 版 ChatGPT Desktop 26.1209.22210 普通启动后，再用同一用户目录传入共享地址启动，第二个进程会正常退出，原进程仍使用私有 stdio。只设置 `CODEX_APP_SERVER_USE_LOCAL_DAEMON=1` 也不能保证桌面使用守护进程。以每个会话实际确认的 `controlSource` 为准。

在此桌面版本和 Codex 0.177.3 共享服务上，插件可在空闲和运行中通过 `thread/settings/update` 更新后续回合的权限。隔离模型测试中，桌面代发的实际回合依次使用工作区、只读、完全访问、工作区。运行中改为只读不会追溯修改已开始的回合。前端按设备、实例、会话、控制来源和是否为预设区分控制菜单，切换连接时重新读取可用操作。

在支持共享连接的 ChatGPT Desktop 上，先保存工作并完全退出 ChatGPT。在应用菜单右键点击「子虚亭适配器」，选择「以共享 Codex 启动 ChatGPT」。桌面便携版需要先运行一次适配器来登记入口。也可从本机终端执行同一操作，以下命令分别适用于 Debian 安装包和桌面便携包根目录。

```sh
# Debian
/usr/lib/agent-space-native/official-plugins/codex/agent-space-adapter-codex --launch-shared-desktop

# Portable
./official-plugins/codex/agent-space-adapter-codex --launch-shared-desktop
```

启动操作使用当前用户的环境。两端应使用相同的 Codex 目录（`POCKET_NATIVE_CODEX_HOME`、`CODEX_HOME` 或默认的 `~/.codex`）。优先复用已有服务。若端点缺失或拒绝连接，入口尝试调用完整 Codex CLI 的 `codex app-server daemon start`。可用 `POCKET_NATIVE_CODEX_CLI` 指定绝对路径，默认从 `PATH` 和 `~/.local/bin` 查找。仅有桌面内置程序时可能无法安装守护进程。套接字权限、服务用户、握手返回的目录或会话查询能力不符合要求时停止启动。入口不会关闭运行中的桌面，也不会通过远程请求启动桌面。

在桌面打开目标会话。保留 `auto` 时，插件在没有原生 IPC 所有者的情况下要求桌面通过 `read_thread` 确认会话，同时核对 `thread/loaded/list` 和 `thread/resume`。工作台快照的 `controlSource` 为 `shared` 才表示该会话已接入共享服务。未确认时仍按原模式代发或只读。显式配置 `shared` 则以指定服务已加载的会话为准，无须桌面确认。该模式不接管私有 stdio 会话。

启动入口仅向本次桌面进程传入 `CODEX_HOME` 和 `CODEX_APP_SERVER_WS_URL`。后者的 `ws+unix` 地址格式属于桌面实现细节，升级后需复核。完全退出后从原图标启动即可恢复平常的连接方式。共享守护进程由 Codex CLI 管理，退出桌面不会自动停止它。

共享连接通过 `turn/start`、`turn/steer`、`turn/interrupt` 控制任务。`thread/settings/update` 的空响应仅表示已受理，插件还要核对同一会话的设置回显或 `thread/settings/updated` 通知。权限变更不通过恢复会话模拟。回合结束时，`itemsView: "summary"` 可以只包含最终答复，`notLoaded` 可以没有条目。插件按原生条目 ID 合并增量，保留用户输入与工具顺序，完整快照才替换已有列表。旧版无标记的非空列表沿用完整快照语义。

桌面网关通过同一条插件管道串行读写。提交 Codex 操作时，等待管道和插件就绪最多 12 秒，提交后单独等待 5 秒接收启动回执。未进入管道就超时或初始化失败时，网关返回 `rejected`。进入管道后丢失回执或结果时保留 `uncertain`，只查询原请求，禁止自动重发。工作台忽略待确认提示只解除本地发送限制，不修改电脑上的操作记录。

会话快照的 `controlSource` 标记来源，取值为 `follower`、`shared`、`observe`、`delegated` 或 `standalone`。网关通过 `codex/execute` 传递快照的 `epoch`，连接更换后拒绝旧请求。旧插件未在 `codex/refresh` 的 `availability.control_mode` 中声明模式时，新网关只使用历史读取能力。

插件启动的 stdio 子进程在回合运行或等待审批时独立于页面订阅。切换会话、关闭工作台或网络断开后，重新订阅同一会话可以接回原进程。子进程退出前，插件会推迟维护更新。

单独发送的新会话首条消息和通过 App Server 发送的普通消息取得回合 ID 后，插件按会话和回合核对历史中的用户消息。由 Codex 桌面直接接管的普通发送沿用桌面回执，先标为已受理，收到后续快照后再更新结果。分页历史使用 `thread_history_1.sqlite` 中的首条用户消息记录，其他会话可核对会话文件。没有分页历史库的旧版 Codex 也可使用带原生条目标识的用户消息回显。仅有回合启动记录时不确认送达。未能在等待时间内确认时，工作台保留待核对状态和草稿，不自动重发。

工作台从最近 512 KiB 的会话记录开始读取。当图片或工具输出把用户提问和回复分隔在不同页时，最新快照会向前补读，最多保留 100 条可见记录，扫描范围不超过 32 MiB。更早的消息可继续分页查看。

桌面工具通道以已保存的事件顺序为准。插件按回合、角色和原生条目标识一对一匹配实时快照，在相邻事件之间插入尚未落盘的内容，保留历史记录的时间戳、附件及详情定位信息。同一回合可以多次追加指令，内容相同的独立消息分别显示。`read_thread` 省略工具输出时，插件仅从已验证的同回合、同标识用户记录恢复转发输入。工作台加载更早的历史页时，使用共同的回复和工具事件限定输入匹配范围，防止跨过这些事件合并同文指令。

Codex 原生插件通过当前实例的 App Server `model/list` 获取模型、推理强度和速度选项。模型选择、新建会话和修改设置使用相同的目录规则。成功返回的空目录也有效。仅在接口不可用、读取失败或只读模式下，依次尝试桌面专用缓存和通用缓存。新模型及推理选项随实例更新，无需配置模型白名单。

项目列表、计数、搜索、筛选与会话详情共用一个归属索引。插件按实例读取桌面的 `list_projects` 和 `list_threads`，只缓存本机 Codex 会话 ID、项目 ID 和项目名称。桌面明确返回 `projectId: null` 时显示未分类。未覆盖的历史记录沿用本地索引及当前主机的显式分配和项目别名，不按工作目录推断。一次刷新最多读取 20 页、每页 50 条，总时限 3 秒。已读取的页可复用 20 秒，完全失败后 5 秒可再查询，创建或分支成功后清除缓存。

插件以只读方式从 `.codex-global-state.sqlite` 的全局设置中读取项目关联和桌面跟随连接的队列快照。仅在该数据库不存在时读取旧版 `.codex-global-state.json`。数据库读取失败或队列格式无效时，插件不会用旧快照覆盖当前队列。

工作台通过状态和会话快照中的 `modelSettingControls.planMode` 与 `modelSettingControls.serviceTier` 判断能否切换计划模式或服务档位。会话快照优先。Codex 实时 App Server 和桌面 follower 可以提供这两项，桌面工具代发无法修改桌面原生设置。旧版 App Server 仅支持恢复会话时，插件会核对模型设置回执，并关闭该会话的计划模式切换。

### Codex 长期目标

工作台沿用 `controls.read` 和 `control.execute`。原生 Codex 插件通过同账号 `CODEX_HOME` 下的 App Server 控制套接字读取 `thread/goal/get`，并使用 `thread/goal/set` 和 `thread/goal/clear` 提交写操作。写入要求实时会话由该 App Server 加载，更新和清除会校验目标引用，重复请求由工作台的操作记录去重。桌面快照包含目标时，控制套接字不可用的实例仍可提供只读目标状态。

### Antigravity 会话权限

启用会话级权限预设的 Antigravity 桌面实例通过 `controls.read` 提供所选会话的预设和继承来源。`control.execute` 写入前复核会话、权限修订标识和当前可用选项，使用原生 `UpdateConversationAnnotations` 合并会话预设，并回读确认。项目和全局权限规则参与原生评估。旧版或受组织限制的实例仍显示可读取的权限说明。

## 五、源码构建与本地验证

```bash
cd desktop/native
cargo build --release --locked --no-default-features --features official-plugins \
  --bin agent-space-adapter-codex \
  --bin agent-space-adapter-dsh \
  --bin agent-space-adapter-antigravity
```

使用打包与隔离冒烟测试脚本验证：

```bash
node scripts/desktop/native-plugin-package.mjs
node --import tsx scripts/desktop/native-smoke.ts <适配器可执行文件> <Codex插件目录>
node --import tsx scripts/desktop/native-dsh-smoke.ts <适配器可执行文件> <DSH插件目录>
node --import tsx scripts/desktop/native-antigravity-smoke.ts <适配器可执行文件> <Antigravity插件目录>
```

> 仓库中 `packages/adapter-sdk` 保留了早期 TypeScript/Node 适配器契约定义与夹具，新插件与桌面端交付请以纯 Rust 原生 SDK 为准。
