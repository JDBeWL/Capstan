use wiremock::{Mock, MockServer};

pub(crate) struct TestServer {
    runtime: tokio::runtime::Runtime,
    server: MockServer,
}

impl TestServer {
    pub(crate) fn start() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let server = runtime.block_on(MockServer::start());
        Self { runtime, server }
    }

    pub(crate) fn uri(&self) -> String {
        self.server.uri()
    }

    pub(crate) fn requests(&self) -> Vec<wiremock::Request> {
        self.runtime
            .block_on(self.server.received_requests())
            .unwrap()
    }
}

pub(crate) trait MountExt {
    fn mount_sync(self, server: &TestServer);
}

impl MountExt for Mock {
    fn mount_sync(self, server: &TestServer) {
        server.runtime.block_on(self.mount(&server.server));
    }
}
