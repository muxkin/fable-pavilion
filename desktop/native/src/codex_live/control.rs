use super::{
    Command, ControlMode, Desktop, Outcome, View, app_server_stream, desktop_tools, follow,
};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::sleep,
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Route {
    Observe,
    Delegate,
    Standalone,
}

impl Route {
    pub(super) fn select(mode: ControlMode, status: &str, cli: bool, can_delegate: bool) -> Self {
        match mode {
            _ if mode.allows_delegation() && can_delegate => Self::Delegate,
            ControlMode::Standalone if cli && status == "notLoaded" => Self::Standalone,
            _ => Self::Observe,
        }
    }
}

impl Command {
    // A request queued on a disappearing connection must never reach its successor.
    pub(super) fn for_view(self, updates: &watch::Sender<Option<Arc<View>>>) -> Option<Self> {
        if Some(self.epoch) == updates.borrow().as_ref().map(|v| v.epoch) {
            Some(self)
        } else {
            let _ = self
                .reply
                .send(Outcome::Rejected("会话连接已变化，请确认状态后重试".into()));
            None
        }
    }
}

async fn run_desktop(
    desktop: &Desktop,
    id: Uuid,
    commands: &mut mpsc::Receiver<Command>,
    updates: &watch::Sender<Option<Arc<View>>>,
) -> anyhow::Result<()> {
    if desktop.mode.follows_desktop() {
        // Only try another transport during discovery. Once a view was published,
        // invalidate its epoch before reconnecting, even if a reply was lost.
        let result = follow(desktop, id, commands, updates).await;
        if result.is_ok() || updates.borrow().is_some() {
            return result;
        }
        if desktop_tools::desktop_loaded(desktop, id).await {
            match app_server_stream::try_run(&desktop.history, id, commands, updates).await {
                Ok(true) => return Ok(()),
                Err(error) if updates.borrow().is_some() => return Err(error),
                _ => {}
            }
        }
    }
    desktop_tools::run(desktop, id, commands, updates).await
}

pub(super) async fn run_thread(
    desktop: Desktop,
    id: Uuid,
    mut commands: mpsc::Receiver<Command>,
    updates: watch::Sender<Option<Arc<View>>>,
) {
    loop {
        let result = if desktop.mode == ControlMode::Shared {
            // The local host selected this socket as authoritative. Never open
            // or delegate a missing thread and leave history to the gateway.
            let history = desktop.history.clone();
            if !tokio::task::spawn_blocking(move || history.anchor(&id.to_string()))
                .await
                .is_ok_and(|result| result.is_ok())
            {
                updates.send_replace(None);
                return;
            }
            match app_server_stream::try_run(&desktop.history, id, &mut commands, &updates).await {
                Ok(true) => Ok(()),
                Ok(false) => Err(anyhow::anyhow!("共享服务尚未加载此会话")),
                Err(error) => Err(error),
            }
        } else {
            run_desktop(&desktop, id, &mut commands, &updates).await
        };
        updates.send_replace(None);
        if result.is_ok() {
            return;
        }
        let retry = sleep(if desktop.mode == ControlMode::Shared {
            Duration::from_secs(3)
        } else {
            Duration::from_millis(1250)
        });
        tokio::pin!(retry);
        loop {
            tokio::select! {
                _ = &mut retry => break,
                command = commands.recv() => {
                    let Some(command) = command else { return };
                    let _ = command.reply.send(Outcome::Rejected("桌面会话暂未同步".into()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polling_respects_control_policy_and_never_defaults_to_standalone() {
        for status in ["notLoaded", "idle", "active", "systemError"] {
            assert_eq!(
                Route::select(ControlMode::default(), status, true, false),
                Route::Observe
            );
            assert_eq!(
                Route::select(ControlMode::default(), status, true, true),
                Route::Delegate
            );
            assert_eq!(
                Route::select(ControlMode::Desktop, status, true, true),
                Route::Observe
            );
            assert_eq!(
                Route::select(ControlMode::Delegated, status, true, false),
                Route::Observe
            );
            assert_eq!(
                Route::select(ControlMode::Standalone, status, false, true),
                Route::Observe
            );
            assert_eq!(
                Route::select(ControlMode::Standalone, status, true, true),
                if status == "notLoaded" {
                    Route::Standalone
                } else {
                    Route::Observe
                }
            );
        }
        assert_eq!(
            Route::select(ControlMode::Delegated, "idle", true, true),
            Route::Delegate
        );
    }
}
