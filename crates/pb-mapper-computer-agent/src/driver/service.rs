//! What only the computer service answers: what it says of itself, its
//! windows and apps, commands and background jobs, and files. The remote
//! desktop has none of these, so there is no fallback.

use super::{Driver, GUI_WAIT, WORK_WAIT};
use crate::remote::CallError;
use bytes::Bytes;
use pb_mapper_computer_proto::{
    Empty, ExecReply, ExecRequest, Failure, FocusRequest, HostInfo, JobOutputReply,
    JobOutputRequest, JobRef, JobsReply, LaunchReply, LaunchRequest, ListDirReply, ListDirRequest,
    ReadFileReply, ReadFileRequest, Request, SpawnReply, SpawnRequest, WindowInfo, WindowsReply,
    WindowsRequest, WriteFileReply, WriteFileRequest,
};
use serde::de::DeserializeOwned;
use std::time::Duration;

impl Driver {
    async fn only_native<T: DeserializeOwned>(
        &self,
        request: Request,
        data: &[u8],
        wait: Duration,
    ) -> Result<(T, Bytes), Failure> {
        self.native(request, data, wait)
            .await
            .map_err(CallError::into_failure)
    }

    pub async fn info(&self) -> Result<HostInfo, Failure> {
        Ok(self.only_native(Request::Info, &[], GUI_WAIT).await?.0)
    }

    pub async fn windows(&self, request: WindowsRequest) -> Result<Vec<WindowInfo>, Failure> {
        Ok(self
            .only_native::<WindowsReply>(Request::Windows(request), &[], GUI_WAIT)
            .await?
            .0
            .windows)
    }

    pub async fn focus(&self, request: FocusRequest) -> Result<(), Failure> {
        self.only_native::<Empty>(Request::Focus(request), &[], GUI_WAIT)
            .await
            .map(drop)
    }

    pub async fn launch(&self, request: LaunchRequest) -> Result<LaunchReply, Failure> {
        Ok(self
            .only_native(Request::Launch(request), &[], GUI_WAIT)
            .await?
            .0)
    }

    pub async fn exec(&self, request: ExecRequest) -> Result<ExecReply, Failure> {
        let timeout = request
            .timeout_ms
            .unwrap_or(pb_mapper_computer_proto::DEFAULT_EXEC_TIMEOUT_MS)
            .min(pb_mapper_computer_proto::MAX_EXEC_TIMEOUT_MS);
        let wait = Duration::from_millis(timeout) + Duration::from_secs(30);
        Ok(self.only_native(Request::Exec(request), &[], wait).await?.0)
    }

    pub async fn spawn(&self, request: SpawnRequest) -> Result<SpawnReply, Failure> {
        Ok(self
            .only_native(Request::Spawn(request), &[], WORK_WAIT)
            .await?
            .0)
    }

    pub async fn jobs(&self) -> Result<JobsReply, Failure> {
        Ok(self.only_native(Request::Jobs, &[], WORK_WAIT).await?.0)
    }

    pub async fn job_output(&self, request: JobOutputRequest) -> Result<JobOutputReply, Failure> {
        Ok(self
            .only_native(Request::JobOutput(request), &[], WORK_WAIT)
            .await?
            .0)
    }

    pub async fn job_kill(&self, job: u32) -> Result<(), Failure> {
        self.only_native::<Empty>(Request::JobKill(JobRef { job }), &[], WORK_WAIT)
            .await
            .map(drop)
    }

    pub async fn read_file(
        &self,
        request: ReadFileRequest,
    ) -> Result<(ReadFileReply, Bytes), Failure> {
        self.only_native(Request::ReadFile(request), &[], WORK_WAIT)
            .await
    }

    pub async fn write_file(
        &self,
        request: WriteFileRequest,
        data: &[u8],
    ) -> Result<WriteFileReply, Failure> {
        Ok(self
            .only_native(Request::WriteFile(request), data, WORK_WAIT)
            .await?
            .0)
    }

    pub async fn list_dir(&self, request: ListDirRequest) -> Result<ListDirReply, Failure> {
        Ok(self
            .only_native(Request::ListDir(request), &[], WORK_WAIT)
            .await?
            .0)
    }
}
