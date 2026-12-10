//! 로그인 작업의 메모리 표. 상태는 `SigningIn`에서 끝 상태(`Cancelled`·`Failed`·`Done`)로
//! 한 번만 바뀐다. `Done`은 `finish_add`·`finish_reauth`가 확정을 돌려준 뒤에만 쓴다.

use std::collections::HashMap;

use super::model::{JobId, LoginJob, LoginKind, LoginState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitionError {
    UnknownJob,
    /// 이미 끝난 작업이다.
    AlreadyFinished,
    /// 끝 상태가 아닌 값으로 끝내려 했다.
    NotTerminal,
    /// 같은 ID의 작업이 이미 있다.
    Duplicate,
}

#[derive(Debug, Default)]
pub struct LoginJobs {
    jobs: HashMap<JobId, LoginJob>,
}

impl LoginJobs {
    pub fn new() -> LoginJobs {
        LoginJobs::default()
    }

    /// `SigningIn`으로 작업을 올린다.
    pub fn start(&mut self, job_id: JobId, kind: LoginKind) -> Result<(), TransitionError> {
        if self.jobs.contains_key(&job_id) {
            return Err(TransitionError::Duplicate);
        }
        self.jobs.insert(
            job_id.clone(),
            LoginJob {
                job_id,
                kind,
                state: LoginState::SigningIn,
                cancel_requested: false,
            },
        );
        Ok(())
    }

    pub fn get(&self, job_id: &JobId) -> Option<&LoginJob> {
        self.jobs.get(job_id)
    }

    /// 취소 요청을 표시한다. `SigningIn`에서만 된다. 로그인 자식을 끝내고 그 종료를 기다린 뒤
    /// `finish_*(Cancelled)`를 부르는 것은 제품 몫이다.
    pub fn request_cancel(&mut self, job_id: &JobId) -> Result<(), TransitionError> {
        let job = self
            .jobs
            .get_mut(job_id)
            .ok_or(TransitionError::UnknownJob)?;
        if job.state.is_terminal() {
            return Err(TransitionError::AlreadyFinished);
        }
        job.cancel_requested = true;
        Ok(())
    }

    /// 끝 상태로 바꾼다. 끝 상태 뒤의 전이는 거절한다.
    pub fn finish(&mut self, job_id: &JobId, state: LoginState) -> Result<(), TransitionError> {
        if !state.is_terminal() {
            return Err(TransitionError::NotTerminal);
        }
        let job = self
            .jobs
            .get_mut(job_id)
            .ok_or(TransitionError::UnknownJob)?;
        if job.state.is_terminal() {
            return Err(TransitionError::AlreadyFinished);
        }
        job.state = state;
        Ok(())
    }

    /// 끝난 작업을 표에서 뺀다.
    pub fn remove(&mut self, job_id: &JobId) -> Option<LoginJob> {
        self.jobs.remove(job_id)
    }
}
