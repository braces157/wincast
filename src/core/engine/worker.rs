use super::{ResultItem, SearchEngine, ViewMode, now_epoch_secs};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

#[derive(Debug, Clone)]
pub struct QueryRequest {
    pub raw_query: String,
    pub mode: ViewMode,
    pub generation: u64,
}

#[derive(Debug, Clone)]
pub struct QueryResponse {
    pub generation: u64,
    pub mode: ViewMode,
    pub routed_query: Option<String>,
    pub is_empty_query: bool,
    pub favorite_count: usize,
    pub suggestion_count: usize,
    pub results: Vec<ResultItem>,
}

struct MailboxState {
    pending: Option<QueryRequest>,
    closed: bool,
}

pub struct QueryWorker {
    mailbox: Arc<(Mutex<MailboxState>, Condvar)>,
    engine: Arc<SearchEngine>,
}

impl QueryWorker {
    pub fn spawn<F>(engine: Arc<SearchEngine>, on_results: F) -> Self
    where
        F: Fn(QueryResponse) + Send + 'static,
    {
        let mailbox: Arc<(Mutex<MailboxState>, Condvar)> = Arc::new((
            Mutex::new(MailboxState {
                pending: None,
                closed: false,
            }),
            Condvar::new(),
        ));
        let worker_mailbox = Arc::clone(&mailbox);
        let worker_engine = Arc::clone(&engine);
        thread::Builder::new()
            .name("wincast-query-worker".to_string())
            .spawn(move || {
                let (lock, cvar) = &*worker_mailbox;
                loop {
                    let req = {
                        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(req) = state.pending.take() {
                                break Some(req);
                            }
                            if state.closed {
                                break None;
                            }
                            state = cvar.wait(state).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some(req) = req else { break };
                    let decision = worker_engine.route_decision(&req.raw_query, &req.mode);
                    let is_empty_query = decision.effective_query.trim().is_empty();
                    let routed_query =
                        (decision.mode != req.mode).then(|| decision.effective_query.clone());
                    let routed_mode = decision.mode.clone();
                    if let Some((results, favorite_count, suggestion_count)) = worker_engine
                        .query_with_decision(
                            &req.raw_query,
                            req.mode,
                            req.generation,
                            now_epoch_secs(),
                            &decision,
                        )
                    {
                        on_results(QueryResponse {
                            generation: req.generation,
                            mode: routed_mode,
                            routed_query,
                            is_empty_query,
                            favorite_count,
                            suggestion_count,
                            results,
                        });
                    }
                }
            })
            .expect("spawn query worker thread");
        Self { mailbox, engine }
    }

    pub fn submit(&self, raw_query: impl Into<String>, mode: ViewMode) -> u64 {
        let raw_query = raw_query.into();
        let (lock, cvar) = &*self.mailbox;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        let generation = self.engine.next_generation();
        state.pending = Some(QueryRequest {
            raw_query,
            mode,
            generation,
        });
        drop(state);
        cvar.notify_one();
        generation
    }

    pub fn cancel_pending(&self) -> u64 {
        self.engine.next_generation()
    }
}

impl Drop for QueryWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.mailbox;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        drop(state);
        cvar.notify_all();
    }
}
