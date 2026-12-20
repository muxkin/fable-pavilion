export interface MemoryCitationEntry {
  source: string;
  lineStart: number;
  lineEnd: number;
  note: string;
}
export type CodexActivity =
  | { kind: 'turn-timing'; state: 'running'; startedAt: number }
  | { kind: 'turn-timing'; state: 'completed'; durationMs: number }
  | { kind: 'compaction'; state: 'running' | 'completed' | 'failed'; automatic?: true }
  | {
      kind: 'subagent';
      state: 'started' | 'completed' | 'interrupted' | 'failed';
      agentId: string;
      name: string;
    };
export type CodexMessageMetadata = { kind: 'memory'; entries: MemoryCitationEntry[] } | CodexActivity;

export type ToolAction =
  | 'read-file'
  | 'list-files'
  | 'search-files'
  | 'run-command'
  | 'web-search'
  | 'open-page'
  | 'find-in-page'
  | 'edit-file'
  | 'load-tool'
  | 'find-tool'
  | 'call-tool';

export interface Message {
  id: string;
  role: 'user' | 'assistant' | 'tool';
  text: string;
  createdAt?: number;
  turnId?: string;
  turnBoundary?: true;
  /** Identifies the same Codex item across live snapshots and persisted history. */
  nativeItemId?: string;
  clientMessageId?: string;
  phase?: string;
  details?: string;
  truncated?: boolean;
  deferred?: boolean;
  changes?: FileDiff[];
  output?: string;
  toolActions?: ToolAction[];
  attachments?: { name: string; path: string; media?: 'image' | 'video' | 'audio' }[];
  skills?: string[];
  plugins?: string[];
  codex?: CodexMessageMetadata;
}
export interface ConversationRequest {
  id: string;
  fingerprint?: string;
  kind:
    | 'command'
    | 'file'
    | 'question'
    | 'async-question'
    | 'permissions'
    | 'elicitation'
    | 'plan'
    | 'unsupported';
  title: string;
  description: string;
  turnId: string | null;
  questions?: {
    id: string;
    header: string;
    question: string;
    detail?: string;
    multiSelect?: boolean;
    intent?: string;
    secret?: boolean;
    options: { label: string; description: string }[];
  }[];
  acceptsWriteInQuestionIds?: boolean;
  actionable: boolean;
  decisions?: ApprovalDecision[];
  changes?: FileDiff[];
  permissionOptions?: { id: string; label: string; details: string }[];
  form?: { schema: Record<string, any>; mode: string };
  url?: string;
}
export type ApprovalDecision = 'accept' | 'acceptForSession' | 'decline' | 'cancel';
export interface FileDiff {
  path: string;
  kind: string;
  diff: string;
}
export interface RequestResponse {
  targetRequestId: string;
  expectedTurnId: string | null;
  expectedFingerprint?: string;
  planDecision?: 'implement' | 'revise';
  feedback?: string;
  decision?: ApprovalDecision;
  answers?: Record<string, string[]>;
  writeInQuestionIds?: string[];
  permissionIds?: string[];
  scope?: 'turn' | 'session';
  action?: 'accept' | 'decline' | 'cancel';
  content?: Record<string, unknown> | null;
}
export interface ThreadSummary {
  id: string;
  title: string;
  cwd: string;
  updatedAt: number;
  projectId?: string | null;
  projectName?: string | null;
}
export interface ProjectSummary {
  id: string;
  name: string;
  count: number;
}
export interface SkillChoice {
  id: string;
  name: string;
  description: string;
  source: string;
  displayName?: string;
  sourceKind?: 'project' | 'personal' | 'system' | 'plugin';
}
export interface PluginChoice {
  id: string;
  name: string;
  description: string;
}
export interface ModelSettingControls {
  planMode: boolean;
  serviceTier: boolean;
}
export interface ThreadView extends ThreadSummary {
  controlSource?: 'follower' | 'shared' | 'observe' | 'delegated' | 'standalone';
  modelSettingControls?: ModelSettingControls;
  historyUnavailable?: boolean;
  historyTrajectoryId?: string;
  historyStepCount?: number;
  controls?: import('./controls.js').ControlState;
  messages: Message[];
  revision: number;
  owner: boolean;
  synchronized: boolean;
  activeTurnId: string | null;
  codexActivity?: 'thinking' | 'tool' | 'compacting' | 'responding';
  runtimeStatus: string;
  model: string | null;
  modelName?: string | null;
  reasoningEffort?: string | null;
  serviceTier?: string | null;
  pendingRequests: number;
  requests?: ConversationRequest[];
  boundedQuestionAvailable?: boolean;
  hasSwarm?: boolean;
  mode?: string;
  queuedMessages?: {
    id: string;
    text: string;
    status: string;
    reason?: string;
    hasAttachments?: boolean;
  }[];
  queueFingerprint?: string;
  canSend: boolean;
  canResumeForSend?: boolean;
  textOnlySend?: boolean;
  canSendFileReferences?: boolean;
  canSteer?: boolean;
  canInterrupt: boolean;
  reason: string | null;
}
export interface GatewayStatus {
  connected: boolean;
  desktopVersion: string | null;
  supportedVersion: boolean;
  writesEnabled: boolean;
  reason: string | null;
  capabilities: {
    send: boolean;
    steer: boolean;
    interrupt: boolean;
    modelSettings: boolean;
    modelSettingControls?: ModelSettingControls;
    nextMessageModel?: boolean;
    questions: boolean;
    approvals: boolean;
    permissionRequests: 'experimental' | false;
    openThread: boolean;
    elicitationForms: 'experimental' | false;
    newThread: boolean;
    renameThread?: boolean;
    forkThread?: boolean;
    forkFromTurn?: boolean;
    voice?: boolean;
    voiceMode?: 'fork';
    queue: boolean;
  };
}
export type OperationState =
  'received' | 'dispatching' | 'accepted' | 'completed' | 'interrupted' | 'failed' | 'rejected' | 'uncertain';
export interface Operation {
  backendId?: string;
  id: string;
  threadId: string;
  kind:
    | 'send'
    | 'steer'
    | 'interrupt'
    | 'settings'
    | 'respond'
    | 'queue'
    | 'queue-remove'
    | 'open'
    | 'create'
    | 'rename'
    | 'fork'
    | 'control';
  state: OperationState;
  resultThreadId?: string;
  turnId: string | null;
  error: string | null;
  createdAt: number;
  updatedAt: number;
}
export type ServerEvent =
  | { type: 'control-receipt'; requestId: string; operation?: Operation; error?: string; notSent?: boolean }
  | { type: 'transport'; p2pAvailable: boolean; stunUrls: string[] }
  | { type: 'p2p-answer'; sdp: string }
  | { type: 'status'; status: GatewayStatus }
  | { type: 'thread'; thread: ThreadView }
  | { type: 'threadDelta'; delta: ThreadDelta }
  | { type: 'operation'; operation: Operation }
  | { type: 'error'; message: string };
export interface ThreadDelta {
  thread: Pick<ThreadView, 'id' | 'revision'> & Partial<Omit<ThreadView, 'messages' | 'id' | 'revision'>>;
  baseRevision: number;
  changes: ({ type: 'put'; message: Message } | { type: 'append'; id: string; text: string })[];
  order?: string[];
}
