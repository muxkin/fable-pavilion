import { beforeEach, expect, it, vi } from 'vitest';
import { createSSRApp } from 'vue';
import { renderToString } from '@vue/server-renderer';
import type { BackendInfo, ModelChoice } from '../src/shared/backends';
import type { ThreadView, GatewayStatus } from '../src/shared/types';

const fixture = vi.hoisted(() => ({ models: [] as ModelChoice[] }));
vi.mock('../src/web/device-session', () => ({
  deviceSession: {
    modelCatalogKey: () => 'fixture',
    contentKey: (key: string) => key,
    online: false,
    cache: { peek: () => ({ models: fixture.models }) },
    onChange: () => () => {},
  },
  remoteFetch: vi.fn(),
}));
vi.mock('../src/web/desktop-keyboard', async () => {
  const { shallowRef } = await import('vue');
  return { useDesktopKeyboard: () => shallowRef(false) };
});
import {
  ModelSettings,
  matchesModelQuery,
  modelSettingControls,
  settingsUpdate,
  writableModelSettings,
} from '../src/web/ModelSettings';
import { NewConversation } from '../src/web/NewConversation';
import { ConversationControls } from '../src/web/ConversationControls';
import { ChatComposer } from '../src/web/ChatComposer';

const view = (effort: string | null = null) =>
  ({
    model: 'fixture-model',
    reasoningEffort: effort,
    serviceTier: null,
    mode: 'default',
    activeTurnId: null,
  }) as ThreadView;
const model = (efforts: string[]): ModelChoice => ({
  id: 'fixture-model',
  name: 'Fixture model',
  efforts,
  defaultEffort: efforts[0] ?? null,
  speeds: [],
});
beforeEach(() => {
  fixture.models = [];
});

async function settings(effort: string | null = null) {
  return renderToString(
    createSSRApp({
      render: () => (
        <ModelSettings
          view={view(effort)}
          disabled={false}
          creation
          onSave={async () => undefined}
          onApplied={() => {}}
        />
      ),
    }),
  );
}
it('uses current-thread model controls independently of queue and omits unsupported settings on save', () => {
  const old = { modelSettings: true, queue: true } as GatewayStatus['capabilities'];
  const live = { ...old, queue: false, modelSettingControls: { planMode: true, serviceTier: true } };
  const snapshot = view('high');
  expect(modelSettingControls(old, snapshot)).toEqual({ planMode: true, serviceTier: true });
  expect(modelSettingControls({ ...old, queue: false }, snapshot)).toEqual({
    planMode: false,
    serviceTier: false,
  });
  expect(modelSettingControls(live, snapshot)).toEqual({ planMode: true, serviceTier: true });
  snapshot.modelSettingControls = { planMode: false, serviceTier: true };
  const controls = modelSettingControls(live, snapshot);
  expect(controls).toEqual({ planMode: false, serviceTier: true });
  const update = settingsUpdate(snapshot, 'plan');
  expect(writableModelSettings(update, controls)).not.toHaveProperty('mode');
  expect(writableModelSettings(update, controls)).not.toHaveProperty('expectedMode');
  expect(writableModelSettings(update, controls)).toMatchObject({
    serviceTier: 'default',
    expectedServiceTier: null,
  });
  expect(writableModelSettings(update, { planMode: true, serviceTier: false })).not.toHaveProperty(
    'serviceTier',
  );
  expect(modelSettingControls({ ...live, modelSettings: false }, snapshot)).toEqual({
    planMode: false,
    serviceTier: false,
  });
});
it('matches model names with or without separators and exposes native reasoning options', async () => {
  const choice = { ...model(['persistent', 'future']), name: 'GPT-6.3-Astra' };
  for (const query of ['6.3Astra', '6.3 astra', 'GPT-6.3-Astra', 'fixture-model'])
    expect(matchesModelQuery(choice, query)).toBe(true);
  expect(matchesModelQuery(choice, '6.2')).toBe(false);
  fixture.models = [choice];
  const markup = await settings('persistent');
  expect(markup).toContain('持续推理');
  expect(markup).toContain('future');
  expect(markup).toContain('<button class="primary">用于新会话</button>');
});
it('allows selecting a model with no independent reasoning setting', async () => {
  fixture.models = [model([])];
  const markup = await settings();
  expect(markup).toContain('<button class="primary">用于新会话</button>');
  expect(markup).not.toContain('aria-label="推理强度"');
});
it('still requires a supported reasoning choice when the model declares choices', async () => {
  fixture.models = [model(['high', 'low'])];
  expect(await settings()).toContain('<button class="primary" disabled>用于新会话</button>');
  expect(await settings('high')).toContain('<button class="primary">用于新会话</button>');
});
it('marks a required creation project without changing optional standalone creation', async () => {
  const render = (requireProject: boolean) =>
    renderToString(
      createSSRApp({
        render: () => (
          <NewConversation
            anchor="new"
            disabled={false}
            active={true}
            requireProject={requireProject}
            knownProjects={[{ id: 'project', name: 'Project', count: 0 }]}
            onCreate={() => {}}
            onDirtyChange={() => {}}
          />
        ),
      }),
    );
  expect(await render(true)).toMatch(/<option value(?:="")? disabled>请选择项目<\/option>/);
  expect(await render(false)).toMatch(/<option value(?:="")?>独立会话<\/option>/);
});

it('shows only the controls offered by the current backend', async () => {
  const render = (skills: boolean) =>
    renderToString(
      createSSRApp({
        render: () => (
          <ConversationControls
            id="thread"
            catalogLoading={false}
            reload={() => {}}
            canWriteGoal={false}
            backend={
              {
                capabilities: {
                  skills: { state: skills ? 'experimental' : 'unsupported' },
                  plugins: { state: 'unsupported' },
                },
              } as BackendInfo
            }
            disabled={false}
            running={false}
            plan={false}
            onAction={() => {}}
            onMode={() => {}}
            onFile={() => {}}
            onSkills={() => {}}
            onPlugins={() => {}}
          />
        ),
      }),
    );
  const unsupported = await render(false);
  expect(unsupported).not.toContain('aria-label="会话权限"');
  expect(unsupported).not.toContain('aria-label="工具"');
  const selectable = await render(true);
  expect(selectable).toContain('aria-label="工具"');
  expect(selectable).toContain('>技能<');
  expect(selectable).not.toContain('>插件<');
});

it('keeps delegated, preset and shared permission controls separate on the same thread', async () => {
  const render = (
    controlSource: ThreadView['controlSource'],
    preset: boolean,
    catalogPreset: boolean,
    bridge = false,
    liveBridge = bridge,
    revision = 'a',
  ) => {
    const state = {
      permission: preset ? null : ':workspace',
      permissionRevision: 'a'.repeat(64),
      permissionPreset: preset,
      permissionBridge: bridge,
    };
    return renderToString(
      createSSRApp({
        render: () => (
          <ConversationControls
            id="thread"
            controlSource={controlSource}
            limitedSend={controlSource === 'delegated'}
            state={state}
            catalog={{
              product: 'codex',
              actions: ['permission'],
              permissions: [{ id: ':workspace', name: '工作区内修改' }],
              presets: [],
              state: {
                ...state,
                permissionPreset: catalogPreset,
                permissionBridge: liveBridge,
                permissionRevision: revision.repeat(64),
              },
            }}
            catalogLoading={false}
            reload={() => {}}
            canWriteGoal={false}
            disabled={false}
            running={!preset}
            plan={false}
            onAction={() => {}}
            onMode={() => {}}
            onFile={() => {}}
            onSkills={() => {}}
            onPlugins={() => {}}
          />
        ),
      }),
    );
  };
  const delegated = await render('delegated', false, false);
  expect(delegated).toContain('桌面管理');
  expect(delegated).not.toContain('工作区内修改');
  expect(delegated).not.toContain('role="menuitemradio"');
  const preset = await render('delegated', true, true);
  expect(preset).toContain('会话权限预设');
  expect(preset).toContain('role="menuitemradio"');
  const bridged = await render('delegated', false, false, true);
  expect(bridged).toContain('会话权限 · 桌面代发');
  expect(bridged).toContain('role="menuitemradio"');
  expect(bridged).not.toContain('桌面管理');
  for (const mismatch of [
    render('delegated', false, false, true, false),
    render('delegated', false, false, false, true),
    render('delegated', false, false, true, true, 'b'),
    render('shared', false, false, false, true),
  ])
    expect(await mismatch).not.toContain('role="menuitemradio"');
  const shared = await render('shared', false, false);
  expect(shared).toContain('共享服务');
  expect(shared).toContain('下一轮生效');
  expect(shared).toContain('role="menuitemradio"');
  expect(await render('delegated', true, false)).not.toContain('role="menuitemradio"');
  expect(await render('shared', false, true)).not.toContain('role="menuitemradio"');
  expect(await render('observe', false, false)).not.toContain('role="menuitemradio"');
});

it('offers interrupt while saving a draft on a running conversation that cannot be steered', async () => {
  const markup = await renderToString(
    createSSRApp({
      render: () => (
        <ChatComposer
          value={{ text: 'next message draft', uploads: [], skills: [], plugins: [] }}
          onChange={() => {}}
          onSubmit={() => {}}
          disabled={false}
          sendDisabled={false}
          running
          canSteer={false}
        />
      ),
    }),
  );
  expect(markup).toContain('>next message draft</textarea>');
  expect(markup).toContain('aria-label="中断任务"');
});

it('keeps the append action on an active conversation without interrupt support', async () => {
  const render = (text: string) =>
    renderToString(
      createSSRApp({
        render: () => (
          <ChatComposer
            value={{ text, uploads: [], skills: [], plugins: [] }}
            onChange={() => {}}
            onSubmit={() => {}}
            disabled={false}
            sendDisabled={!text}
            running
            canSteer
            canInterrupt={false}
          />
        ),
      }),
    );
  const appendButton = /<button\b[^>]*aria-label="追加指令 ↑"[^>]*>/;
  expect((await render('')).match(appendButton)?.[0]).toContain(' disabled');
  const writing = (await render('next instruction')).match(appendButton)?.[0];
  expect(writing).toBeDefined();
  expect(writing).not.toContain(' disabled');
});

it('keeps the disabled stop button when a running session supports neither interrupt nor steer', async () => {
  const html = await renderToString(
    createSSRApp({
      render: () => (
        <ChatComposer
          value={{ text: '', uploads: [], skills: [], plugins: [] }}
          onChange={() => {}}
          onSubmit={() => {}}
          disabled={false}
          sendDisabled
          running
          canSteer={false}
          canInterrupt={false}
        />
      ),
    }),
  );
  expect(html).toContain('aria-label="中断任务"');
  expect(html).not.toContain('aria-label="追加指令 ↑"');
});
