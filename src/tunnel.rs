use serde::{Deserialize, Serialize};
use tokio::{sync::oneshot, task::JoinHandle};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TunnelProvider {
    #[default]
    Ngrok,
    Cloudflare,
}

impl TunnelProvider {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Ngrok => "ngrok",
            Self::Cloudflare => "Cloudflare",
        }
    }

    pub(crate) const fn short_label(self) -> &'static str {
        match self {
            Self::Ngrok => "ng",
            Self::Cloudflare => "CF",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum TunnelStatus {
    Starting,
    Running,
    Stopped,
}

impl TunnelStatus {
    pub(crate) const fn link_status(self) -> Option<bool> {
        match self {
            Self::Starting => None,
            Self::Running => Some(true),
            Self::Stopped => Some(false),
        }
    }
}

pub(crate) enum TunnelTask {
    Ngrok(JoinHandle<()>),
    Cloudflare {
        task: JoinHandle<()>,
        stop: oneshot::Sender<()>,
    },
}

impl TunnelTask {
    pub(crate) async fn stop(self) {
        match self {
            Self::Ngrok(task) => {
                task.abort();
                let _ = task.await;
            }
            Self::Cloudflare { task, stop } => {
                let _ = stop.send(());
                let _ = task.await;
            }
        }
    }
}
