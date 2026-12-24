use super::client::{self, connect};
use super::endpoint::Endpoint;
use super::server::{Access, Listener};
use super::stream::TimedSocket;
use crate::exchange::Limit;
use crate::test_support::TempDir;
use crate::{Reply, Request};
use anyhow::Result;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[derive(Clone)]
pub(crate) struct TestAddress(Arc<TempDir>);

impl TestAddress {
    pub(crate) fn new() -> Self {
        Self(Arc::new(TempDir::new()))
    }

    pub(crate) fn path(&self) -> PathBuf {
        self.0 .0.join("compass.sock")
    }

    pub(crate) fn listener(&self) -> Listener {
        Listener::claim(&self.path(), Access::Owner).unwrap()
    }

    pub(crate) fn touch(&self) -> Result<()> {
        Ok(connect(&self.path(), ample()).map(drop)?)
    }

    pub(crate) fn exchange(&self, request: Request, limit: Limit) -> Result<Reply> {
        client::exchange(&[Endpoint::at(self.path())], &request, limit)
    }

    pub(crate) fn connect(&self, limit: Limit) -> TimedSocket {
        TimedSocket::new(connect(&self.path(), ample()).unwrap(), limit)
    }

    pub(crate) fn serve_one(&self, handle: impl FnOnce(UnixStream) + Send + 'static) {
        let listener = UnixListener::bind(self.path()).unwrap();
        thread::spawn(move || handle(listener.accept().unwrap().0));
    }

    pub(crate) fn leave_stale(&self) {
        drop(UnixListener::bind(self.path()).unwrap());
    }
}

fn ample() -> Limit {
    Limit::total(Duration::from_secs(2))
}

pub(crate) fn limit_to(stream: &mut TimedSocket, limit: Limit) {
    (stream.receive, stream.send) = (limit, limit);
}
