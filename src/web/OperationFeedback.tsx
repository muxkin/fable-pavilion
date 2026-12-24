import { tsxComponent } from './tsx-component';
import { shallowRef } from 'vue';
import { watchRender, writeRef } from './render-effects';

import type { Operation } from '../shared/types';
import { Icon } from './Icon';

const actions: Record<Operation['kind'], string> = {
  send: '发送',
  steer: '追加指令',
  queue: '加入队列',
  'queue-remove': '移除排队',
  create: '创建会话',
  rename: '会话改名',
  fork: '创建分支',
  open: '打开会话',
  interrupt: '停止任务',
  respond: '提交回复',
  settings: '保存设置',
  control: '应用设置',
};
export function operationActivity(operation?: Operation): string | undefined {
  return operation && ['received', 'dispatching'].includes(operation.state)
    ? `正在${actions[operation.kind]}…`
    : undefined;
}

/** Delivery feedback is separate from task execution and from transport failures. */
export const OperationFeedback = tsxComponent(function OperationFeedback(_props: {
  operation?: Operation;
  onCheck?: () => Promise<void>;
  onRetry?: () => void;
  onDismiss?: () => void;
  onRestore?: () => void;
}) {
  const checkingState = shallowRef(false);
  const setChecking = writeRef(checkingState);
  const checkErrorState = shallowRef('');
  const setCheckError = writeRef(checkErrorState);
  const checkedState = shallowRef(false);
  const setChecked = writeRef(checkedState);
  const watchCheckError = watchRender();
  return ({ operation, onCheck, onRetry, onDismiss, onRestore }) => {
    const checking = checkingState.value;
    const checkError = checkErrorState.value;
    const checked = checkedState.value;
    const id = operation?.id,
      state = operation?.state;
    watchCheckError(() => {
      setCheckError('');
      setChecked(false);
    }, [id, state]);
    if (!operation) return null;
    const uncertain = state === 'uncertain';
    const sending = ['send', 'steer', 'queue'].includes(operation.kind);
    const failed = state === 'failed' || state === 'rejected';
    // Normal progress belongs to the send button; only actionable problems need a banner.
    if (!uncertain && !failed) return null;
    const message = uncertain
      ? `${sending ? '发送' : '操作'}结果待确认`
      : state === 'rejected'
        ? `未能${actions[operation.kind]}`
        : '任务未完成';
    const detail = uncertain
      ? operation.kind === 'open'
        ? '桌面尚未确认会话已打开。可以重试连接，或在电脑上打开此会话。'
        : checked && sending && onDismiss
          ? '仍未收到回执。请查看会话，确认后再决定是否重发。'
          : `${sending ? '草稿已保留，' : ''}请先核对状态，避免重复${sending ? '发送' : '操作'}。`
      : operation.error || (state === 'rejected' ? '草稿已保留，可检查后重试。' : '可在操作记录中查看详情。');
    return (
      <div class={`delivery-feedback ${uncertain ? 'waiting' : 'failed'}`} data-operation-id={id}>
        <span class="delivery-indicator" aria-hidden="true">
          <Icon name={uncertain ? 'clock' : 'info'} size={16} />
        </span>
        <div
          class="delivery-copy"
          role={failed ? 'alert' : 'status'}
          aria-live={failed ? 'assertive' : 'polite'}
          aria-atomic="true"
        >
          <span>{message}</span>
          {detail && <small>{detail}</small>}
          {checkError && <small>{checkError}</small>}
        </div>
        {uncertain && onCheck && (
          <button
            type="button"
            disabled={checking}
            onClick={() => {
              setChecking(true);
              setCheckError('');
              void onCheck()
                .then(() => setChecked(true))
                .catch(() => setCheckError('暂时无法核对，请恢复连接后再试。'))
                .finally(() => setChecking(false));
            }}
          >
            {checking ? '核对中…' : '核对状态'}
          </button>
        )}
        {uncertain && checked && onDismiss && (
          <div class="outgoing-actions">
            {onRestore && (
              <button type="button" disabled={checking} onClick={onRestore}>
                移回输入框
              </button>
            )}
            <button type="button" disabled={checking} onClick={onDismiss}>
              忽略并继续
            </button>
          </div>
        )}
        {state === 'rejected' && onRetry && (
          <button type="button" onClick={onRetry}>
            发送草稿
          </button>
        )}
        {failed && onDismiss && (
          <button type="button" class="delivery-dismiss" aria-label="关闭提示" onClick={onDismiss}>
            <Icon name="close" size={14} />
          </button>
        )}
      </div>
    );
  };
});
