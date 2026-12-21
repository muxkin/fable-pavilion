import { tsxComponent } from './tsx-component';
import { shallowRef } from 'vue';
import { writeRef, watchRender } from './render-effects';
import { capabilityEnabled, type BackendInfo } from '../shared/backends';
import type { ControlAction, ControlCatalog, ControlState } from '../shared/controls';
import type { ThreadView } from '../shared/types';
import { remoteFetch } from './device-session';
import { exportSessionLog, downloadFile } from './file-client';
import { ComposerPopover } from './ComposerPopover';
import { Icon } from './Icon';
import { ComposerToolEntries } from './ComposerToolPicker';
import { GoalControls } from './workspace/GoalControls';

export type ControlSection = 'permission' | 'tools' | 'preset' | 'goal' | 'feedback' | 'file';
const permissionNames: Record<string, string> = {
  ':read-only': '只读',
  'read-only': '只读',
  ':workspace': '工作区内修改',
  'workspace-write': '工作区内修改',
  ':danger-full-access': '完全访问',
  'danger-full-access': '完全访问',
  auto: '自动审批',
  custom: '自定义权限',
};
const permissionHints: Record<string, string> = {
  ':read-only': '查看文件，不修改工作区',
  ':workspace': '在工作区内读写，其他操作按需审批',
  ':danger-full-access': '不受沙箱限制，操作无需逐次审批',
};
const headings = {
  tools: '工具',
  preset: 'Agent 预设',
  goal: '长期目标',
  feedback: '会话反馈',
  file: '工作区文件',
  permission: '会话权限',
};

export const ConversationControls = tsxComponent(function ConversationControls(_props: {
  id: string;
  state?: ControlState;
  controlSource?: ThreadView['controlSource'];
  backend?: BackendInfo;
  disabled: boolean;
  connected?: boolean;
  catalog?: ControlCatalog;
  catalogLoading: boolean;
  catalogError?: string;
  reload: () => void;
  canWriteGoal: boolean;
  goalOperationError?: string;
  limitedSend?: boolean;
  modeDisabled?: boolean;
  running: boolean;
  plan: boolean;
  onMode: (mode: 'default' | 'plan') => void;
  onSkills: () => void;
  onPlugins: () => void;
  onAction: (action: ControlAction) => void;
  onFile: (path: string) => void;
  request?: { target: ControlSection; sequence: number; anchor?: HTMLElement };
}) {
  const errorState = shallowRef('');
  const setError = writeRef(errorState);
  const sectionState = shallowRef<ControlSection>('tools');
  const setSection = writeRef(sectionState);
  const feedbackState = shallowRef('');
  const setFeedback = writeRef(feedbackState);
  const queryState = shallowRef('');
  const setQuery = writeRef(queryState);
  const filesState = shallowRef<{ path: string; name: string }[]>([]);
  const setFiles = writeRef(filesState);
  const searchedState = shallowRef(false);
  const setSearched = writeRef(searchedState);
  const workingState = shallowRef<'files' | 'export' | null>(null);
  const setWorking = writeRef(workingState);
  const watchSection = watchRender();
  return ({
    id,
    state,
    controlSource,
    backend,
    disabled,
    connected = true,
    catalog,
    catalogLoading,
    catalogError,
    reload,
    canWriteGoal,
    goalOperationError,
    limitedSend,
    modeDisabled,
    running,
    plan,
    onMode,
    onSkills,
    onPlugins,
    onAction,
    onFile,
    request,
  }) => {
    const error = errorState.value || catalogError;
    const section = sectionState.value;
    const feedback = feedbackState.value;
    const query = queryState.value;
    const files = filesState.value;
    const searched = searchedState.value;
    const working = workingState.value;
    watchSection(() => {
      if (request && request.target !== 'permission') setSection(request.target);
    }, [request]);
    const current = state?.permissionRevision
      ? state
      : state && catalog?.state
        ? { ...state, ...catalog.state }
        : (catalog?.state ?? state);
    const locked = disabled || !!working;
    const has = (name: ControlAction['action']) => catalog?.actions.includes(name);
    const showGoal = has('goal') || !!catalog?.goal || !!catalog?.goalUnavailableReason;
    const skills = !limitedSend && (!backend || capabilityEnabled(backend.capabilities.skills));
    const plugins = !limitedSend && capabilityEnabled(backend?.capabilities.plugins);
    const antigravity = backend?.product === 'antigravity';
    const delegated = controlSource === 'delegated';
    const preset = (delegated || !!limitedSend) && state?.permissionPreset === true;
    const bridged = delegated && !preset && state?.permissionBridge === true;
    const desktopManaged = delegated && !preset && !bridged;
    const shared = controlSource === 'shared';
    const canChangePermission =
      has('permission') &&
      controlSource !== 'observe' &&
      (bridged
        ? connected &&
          !catalogError &&
          !catalogLoading &&
          catalog?.state?.permissionBridge === true &&
          !catalog.state.permissionPreset &&
          !!state?.permissionRevision &&
          state.permissionRevision === catalog.state.permissionRevision
        : (delegated || limitedSend
            ? preset && catalog?.state?.permissionPreset === true
            : !catalog?.state?.permissionPreset) && !catalog?.state?.permissionBridge);
    const showPermission =
      desktopManaged ||
      preset ||
      canChangePermission ||
      (!antigravity && !!current?.permission) ||
      request?.target === 'permission';
    const showTools =
      skills ||
      plugins ||
      backend?.presentation?.fileReferences ||
      backend?.presentation?.exportLog ||
      backend?.presentation?.plan === 'settings' ||
      catalog?.actions.some((name) => name !== 'permission') ||
      showGoal ||
      (request && request.target !== 'permission');
    const permission = catalog?.permissions.find((p) => p.id === current?.permission);
    const permissionName = desktopManaged
      ? '桌面管理'
      : (permissionNames[current?.permission ?? ''] ?? permission?.name ?? current?.permission ?? '权限');
    const permissionHeading = bridged
      ? '会话权限 · 桌面代发'
      : preset
        ? '会话权限预设'
        : shared
          ? '会话权限 · 共享服务'
          : '会话权限';
    const permissionUnavailable =
      catalog?.permissionUnavailableReason ||
      (antigravity ? '请在电脑上的 Antigravity 查看或修改权限。' : '当前会话不支持修改权限');
    const action = (a: ControlAction) => {
      setError('');
      onAction(a);
    };
    const openSection = (next: ControlSection) => {
      setSection(next);
      setError('');
      if (next === 'goal' && connected) reload();
    };
    const search = async () => {
      setWorking('files');
      setError('');
      try {
        const r = await remoteFetch(
          `/api/threads/${encodeURIComponent(id)}/references?q=${encodeURIComponent(query)}`,
        );
        const data = await r.json();
        if (!r.ok) throw Error(data.error);
        setFiles(data.files);
        setSearched(true);
      } catch (e) {
        setError((e as Error).message);
      } finally {
        setWorking(null);
      }
    };
    return (
      <>
        <ComposerPopover
          hidden={!showPermission}
          label="会话权限"
          title={preset ? `权限预设：${permissionName}` : `会话权限：${permissionName}`}
          menu={!desktopManaged}
          className="permission-trigger"
          openRequest={request?.target === 'permission' ? request.sequence : 0}
          onOpen={reload}
          trigger={
            <>
              <Icon name="shield" size={17} />
              <span title={permissionName}>
                {preset && (current?.permission ? '预设 · ' : '预设')}
                {permissionName === '工作区内修改' ? '工作区' : permissionName}
              </span>
              <Icon name="down" size={13} />
            </>
          }
          children={(close) => (
            <>
              <p class="popover-eyebrow">{permissionHeading}</p>
              {desktopManaged && (
                <p class="popover-note">消息由桌面代发。请在 ChatGPT 桌面查看或修改此会话的权限。</p>
              )}
              {bridged && <p class="popover-note">仅修改此会话的代发权限。桌面输入框可以使用其他权限。</p>}
              {preset && canChangePermission && <p class="popover-note">{current?.permissionDescription}</p>}
              {!desktopManaged && catalogError && (
                <p class="popover-error" role="alert">
                  {catalogError}
                  <button type="button" onClick={reload}>
                    重试
                  </button>
                </p>
              )}
              {!desktopManaged && (!catalog || (bridged && catalogLoading)) && !catalogError && connected && (
                <p class="popover-note">正在读取权限…</p>
              )}
              {!desktopManaged &&
                catalog &&
                ((current?.permission && !permission) || !canChangePermission) && (
                  <p class="permission-custom">
                    <strong>{permissionName}</strong>
                    {(current?.permissionDescription || permission?.description || !antigravity) && (
                      <span>
                        {current?.permissionDescription || permission?.description || '保留当前原生配置'}
                      </span>
                    )}
                  </p>
                )}
              {canChangePermission &&
                catalog?.permissions.map((p) => (
                  <button
                    key={p.id}
                    type="button"
                    role="menuitemradio"
                    aria-checked={current?.permission === p.id}
                    disabled={locked || (antigravity && (catalogLoading || !!error))}
                    class="permission-option"
                    onClick={() => {
                      if (preset || current?.permission !== p.id)
                        action({
                          action: 'permission',
                          value: p.id,
                          expected: current?.permission ?? null,
                          expectedRevision: current?.permissionRevision,
                        });
                      close();
                    }}
                  >
                    <span>
                      <strong>{permissionNames[p.id] ?? p.name}</strong>
                      {(p.description || permissionHints[p.id]) && (
                        <small>{p.description || permissionHints[p.id]}</small>
                      )}
                    </span>
                    {current?.permission === p.id && <Icon name="check" size={18} />}
                  </button>
                ))}
              {!desktopManaged &&
                !catalogLoading &&
                (catalog || (antigravity && !connected)) &&
                !canChangePermission && <p class="popover-note">{permissionUnavailable}</p>}
              {running && !desktopManaged && (
                <p class="popover-note permission-timing">
                  {shared ? '修改从下一轮生效，当前任务继续使用原权限。' : '正在执行的任务遵守原生生效时机'}
                </p>
              )}
            </>
          )}
        />
        <ComposerPopover
          hidden={!showTools}
          label="工具"
          className="composer-tool-trigger"
          openRequest={request && request.target !== 'permission' ? request.sequence : 0}
          openRequestAnchor={request?.anchor}
          onOpen={reload}
          trigger={
            <>
              <Icon name="plus" size={18} />
              <span>工具</span>
            </>
          }
          children={(close) => (
            <>
              <header class="popover-heading">
                {section !== 'tools' && (
                  <button
                    type="button"
                    class="icon-button"
                    aria-label="返回工具"
                    onClick={() => setSection('tools')}
                  >
                    <Icon name="back" size={18} />
                  </button>
                )}
                <h2>{headings[section]}</h2>
                <button type="button" class="icon-button" aria-label="关闭工具" onClick={() => close()}>
                  <Icon name="close" size={18} />
                </button>
              </header>
              {error && (
                <p class="popover-error" role="alert">
                  {error}
                  {catalogError && (
                    <button type="button" onClick={reload}>
                      重试
                    </button>
                  )}
                </p>
              )}
              {section === 'tools' && (
                <>
                  {(backend?.presentation?.plan === 'settings' || has('plan')) && (
                    <button
                      type="button"
                      class="control-row"
                      role="switch"
                      aria-label="计划模式"
                      aria-checked={plan}
                      disabled={disabled || modeDisabled}
                      onClick={() => onMode(plan ? 'default' : 'plan')}
                    >
                      <Icon name="plan" size={19} />
                      <span>
                        <strong>计划模式</strong>
                        <small>
                          {running && backend?.presentation?.plan === 'settings'
                            ? '应用到下一轮'
                            : '先讨论方案，再开始实施'}
                        </small>
                      </span>
                      <span class={`mode-switch ${plan ? 'on' : ''}`} />
                    </button>
                  )}
                  {has('preset') && (
                    <button type="button" class="control-row" onClick={() => openSection('preset')}>
                      <Icon name="user" size={19} />
                      <span>
                        <strong>Agent 预设</strong>
                        <small>
                          {catalog?.presets.find((p) => p.id === current?.preset)?.name ||
                            current?.preset ||
                            '原生默认'}
                        </small>
                      </span>
                      <Icon name="chevron" size={16} />
                    </button>
                  )}
                  {(skills || plugins) && (
                    <>
                      <div class="control-divider" />
                      <ComposerToolEntries
                        skills={skills}
                        plugins={plugins}
                        onChoose={(kind) => {
                          close();
                          if (kind === 'plugins') onPlugins();
                          else onSkills();
                        }}
                      />
                    </>
                  )}
                  {showGoal && (
                    <button type="button" class="control-row compact" onClick={() => openSection('goal')}>
                      <Icon name="target" size={19} />
                      <span>目标</span>
                      <Icon name="chevron" size={16} />
                    </button>
                  )}
                  {backend?.presentation?.fileReferences && (
                    <button type="button" class="control-row compact" onClick={() => openSection('file')}>
                      <Icon name="folder" size={19} />
                      <span>工作区文件</span>
                      <Icon name="chevron" size={16} />
                    </button>
                  )}
                  {has('compact') && (
                    <button
                      type="button"
                      class="control-row compact"
                      disabled={locked}
                      onClick={() => {
                        action({ action: 'compact' });
                        close();
                      }}
                    >
                      <Icon name="stack" size={19} />
                      <span>压缩上下文</span>
                    </button>
                  )}
                  {has('feedback') && (
                    <button type="button" class="control-row compact" onClick={() => openSection('feedback')}>
                      <Icon name="chat" size={19} />
                      <span>反馈</span>
                      <Icon name="chevron" size={16} />
                    </button>
                  )}
                  {backend?.presentation?.exportLog && (
                    <button
                      type="button"
                      class="control-row compact"
                      disabled={locked}
                      onClick={async () => {
                        setWorking('export');
                        setError('');
                        try {
                          downloadFile(await exportSessionLog(id));
                        } catch (e) {
                          setError((e as Error).message);
                        } finally {
                          setWorking(null);
                        }
                      }}
                    >
                      <Icon name="download" size={19} />
                      <span>
                        {working === 'export'
                          ? '正在导出…'
                          : backend?.product === 'antigravity'
                            ? '导出会话日志'
                            : '下载日志 ZIP'}
                      </span>
                    </button>
                  )}
                </>
              )}
              {section === 'preset' && (
                <>
                  {current?.presetLocked && <p class="popover-note">首轮已开始，Agent 预设由原实例固定。</p>}
                  {catalog?.presets.map((p) => (
                    <button
                      key={p.id}
                      type="button"
                      class="permission-option"
                      disabled={locked || current?.presetLocked}
                      onClick={() => action({ action: 'preset', value: p.id })}
                    >
                      <span>
                        <strong>{p.name}</strong>
                        {p.description && <small>{p.description}</small>}
                      </span>
                      {current?.preset === p.id && <Icon name="check" size={18} />}
                    </button>
                  ))}
                </>
              )}
              {section === 'goal' && (
                <>
                  {goalOperationError && (
                    <p class="popover-error" role="alert">
                      {goalOperationError}
                    </p>
                  )}
                  <GoalControls
                    goal={catalog?.goal}
                    writable={canWriteGoal && !!has('goal')}
                    disabled={locked || catalogLoading || !!catalogError}
                    loading={connected && catalogLoading}
                    objectiveMaxLength={catalog?.goalObjectiveMaxLength}
                    unavailableReason={catalog?.goalUnavailableReason}
                    onAction={action}
                  />
                </>
              )}
              {section === 'feedback' && (
                <div class="control-form">
                  <p class="popover-note">提交到 DSH 原生反馈服务，按原实例设置可能附带会话日志。</p>
                  <label for={`feedback-${id}`}>反馈内容</label>
                  <textarea
                    id={`feedback-${id}`}
                    aria-label="反馈内容"
                    value={feedback}
                    onInput={(e) => setFeedback((e.currentTarget as HTMLTextAreaElement).value)}
                  />
                  <button
                    type="button"
                    class="primary"
                    disabled={locked || !feedback.trim()}
                    onClick={() => action({ action: 'feedback', text: feedback })}
                  >
                    提交反馈
                  </button>
                </div>
              )}
              {section === 'file' && (
                <div class="control-form">
                  <label for={`file-${id}`}>查找工作区文件</label>
                  <div class="control-search">
                    <input
                      id={`file-${id}`}
                      aria-label="查找工作区文件"
                      placeholder="输入文件名或路径"
                      value={query}
                      onInput={(e) => setQuery((e.currentTarget as HTMLInputElement).value)}
                      onKeydown={(e) => {
                        if (e.key === 'Enter') {
                          e.preventDefault();
                          if (!locked) void search();
                        }
                      }}
                    />
                    <button type="button" disabled={locked} onClick={() => void search()}>
                      {working === 'files' ? '查找中…' : '查找'}
                    </button>
                  </div>
                  {searched && !files.length && <p class="popover-note">没有找到匹配文件</p>}
                  {files.map((f) => (
                    <button
                      type="button"
                      class="control-file"
                      key={f.path}
                      title={f.path}
                      onClick={() => {
                        onFile(f.path);
                        close();
                      }}
                    >
                      <Icon name="attach" size={17} />
                      <span>{f.name}</span>
                    </button>
                  ))}
                </div>
              )}
            </>
          )}
        />
      </>
    );
  };
});
