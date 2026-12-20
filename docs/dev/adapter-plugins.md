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

### Codex 会话控制模式

在各实例的 `config.controlMode` 中指定模式。默认实例还可用 `POCKET_NATIVE_CODEX_CONTROL_MODE` 覆盖该配置。未配置时使用 `auto`，不接受未知值。切换配置后重启适配器。远程消息不能改变模式。

| 模式 | 已有会话 | 新会话 |
| --- | --- | --- |
| `auto` | 优先按 `desktop` 规则连接。没有确认原生会话时，桌面同时提供 `read_thread` 和 `send_message_to_thread` 才能代发 | 具备代发能力且桌面提供 `list_projects` 与 `create_thread` 时，按 `delegated` 规则新建 |
| `desktop` | 使用桌面 IPC 跟随会话持有者。IPC 不可用时，只有桌面 `read_thread` 确认本机目标处于 `active` 或 `idle`，并且共享 App Server 的 `thread/loaded/list` 包含同一 ID，才尝试加入。核对 `thread/resume` 响应后，通过同一连接处理输入、设置、实时事件和审批 | 在 Codex 桌面新建。工作台不会用工具代发首条消息 |
| `shared` | 信任本机所选 Codex 主目录的共享 App Server。只加入该服务已加载且本机历史可见的会话。无需桌面工具确认，桌面未运行时也可能控制该服务中的会话 | 在连接同一服务的桌面新建并打开 |
| `delegated` | 通过桌面 `send_message_to_thread` 代发，支持文本和文件引用。消息可能带有 ChatGPT 来源标签，无法读取或指定桌面输入框的权限 | 使用 `list_projects` 取得桌面项目 ID，`create_thread` 一次提交项目和首条消息。回执不明确时不重发 |
| `standalone` | 桌面报告 `notLoaded` 时，发送前复核状态并启动内置 `codex app-server --listen stdio://`。写锁冲突、连接失败或指定权限未获确认时拒绝发送 | 独立创建空会话，再提交原生首条输入。支持技能、插件、自定义目录和原生图片。桌面侧栏可能显示未分类 |

自动模式按会话选择通道，不启动独立服务。代发期间，桌面决定执行权限，工作台不提供原生权限修改、审批或中断。原生连接恢复时重新确认会话，旧连接的请求不会在新连接上重发。显式选择 `desktop` 或 `shared` 时，原生连接不可用就只读。独立模式遇到已加载的桌面会话时也只提供查看。数据库中的历史权限不代表桌面输入框的当前选择。

#### Linux 共享服务接入

仅在确认桌面和适配器要使用同一个本机服务时选择 `shared`。插件校验 Unix 套接字归属和权限、握手返回的 Codex 主目录、`thread/loaded/list` 和 `thread/resume` 返回的会话 ID 与状态。连接不可用时仅提供历史，无法借此接管私有 stdio 进程中的会话。服务已加载某个会话并不能证明桌面当前打开了它。

在支持该启动参数的 Linux 版 ChatGPT Desktop 上，先保存工作并完全退出桌面。确认本机服务已启动，使用同一用户和同一 `CODEX_HOME` 启动桌面。以下示例使用默认的本机套接字路径。

```sh
socket="${CODEX_HOME:-$HOME/.codex}/app-server-control/app-server-control.sock"
test -S "$socket" && CODEX_APP_SERVER_WS_URL="ws+unix://localhost${socket}:/rpc" chatgpt
```

若套接字不存在，可先查看 `codex app-server daemon version`，在支持此命令的版本上按需运行 `codex app-server daemon start`。适配器配置为 `shared` 后，在桌面打开目标会话，核对工作台的 `controlSource` 和双方的权限。仅设置 `CODEX_APP_SERVER_USE_LOCAL_DAEMON=1` 不能证明桌面已连接该服务。上面的 URL 是桌面实现细节，升级后需复核。恢复原配置时完全退出桌面，去掉 URL 覆盖，适配器切回 `desktop`，分别重新启动。

共享连接通过 `turn/start`、`turn/steer`、`turn/interrupt` 控制任务。`thread/settings/update` 的空响应仅表示已受理，插件还要核对同一会话的设置回显或 `thread/settings/updated` 通知。权限变更不通过恢复会话模拟。回合结束时，`itemsView: "summary"` 可以只包含最终答复，`notLoaded` 可以没有条目。插件按原生条目 ID 合并增量，保留用户输入与工具顺序，完整快照才替换已有列表。旧版无标记的非空列表沿用完整快照语义。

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
