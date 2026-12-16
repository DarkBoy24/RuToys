//! Multi-threaded search engine with generation IDs, cancellation, streaming and dedup.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tracing::warn;

use crate::search::cancellation::CancellationToken;
use crate::search::provider::{ProviderRequest, SearchProvider};
use crate::search::query::ParsedQuery;
use crate::search::ranking::rank_results;
use crate::search::result::{ProviderId, ResultId, SearchResult};

/// Engine-wide limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineConfig {
    /// Maximum number of merged results present in a snapshot.
    pub max_results: usize,
    /// Hard cap on results requested from each provider.
    pub per_provider_limit: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_results: 10,
            per_provider_limit: 8,
        }
    }
}

/// Events emitted by the engine. Every event carries the query generation it belongs to.
#[derive(Debug, Clone)]
pub enum SearchEvent {
    /// Incremental ranked snapshot after one provider completed.
    Results {
        generation: u64,
        results: Vec<SearchResult>,
    },
    /// One provider failed; other providers continue.
    ProviderFailed {
        generation: u64,
        provider: ProviderId,
        message: String,
    },
    /// All eligible providers finished for this generation.
    Finished { generation: u64 },
}

impl SearchEvent {
    pub fn generation(&self) -> u64 {
        match self {
            Self::Results { generation, .. }
            | Self::ProviderFailed { generation, .. }
            | Self::Finished { generation } => *generation,
        }
    }
}

/// Callback used to wake the UI thread when new events are available.
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

struct EventQueue {
    events: Mutex<VecDeque<SearchEvent>>,
    condvar: Condvar,
}

impl EventQueue {
    fn new() -> Self {
        Self {
            events: Mutex::new(VecDeque::new()),
            condvar: Condvar::new(),
        }
    }

    fn push_and_wake(&self, event: SearchEvent, wake: Option<&WakeCallback>) {
        {
            let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
            guard.push_back(event);
            self.condvar.notify_all();
        }
        if let Some(wake) = wake {
            wake();
        }
    }

    fn drain(&self) -> Vec<SearchEvent> {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        guard.drain(..).collect()
    }

    fn wait_next(&self, timeout: Duration) -> Option<SearchEvent> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(event) = guard.pop_front() {
                return Some(event);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (next_guard, _) = self
                .condvar
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            guard = next_guard;
        }
    }
}

/// Merges incremental provider batches, deduplicates by stable result id, ranks and caps.
struct Aggregator {
    by_id: HashMap<ResultId, SearchResult>,
    max_results: usize,
}

impl Aggregator {
    fn new(max_results: usize) -> Self {
        Self {
            by_id: HashMap::new(),
            max_results,
        }
    }

    fn merge(&mut self, batch: Vec<SearchResult>) -> Vec<SearchResult> {
        for result in batch {
            match self.by_id.get_mut(&result.id) {
                Some(existing) => {
                    if result.score > existing.score {
                        *existing = result;
                    }
                }
                None => {
                    self.by_id.insert(result.id.clone(), result);
                }
            }
        }
        let mut merged: Vec<SearchResult> = self.by_id.values().cloned().collect();
        rank_results(&mut merged, self.max_results);
        merged
    }
}

/// Asynchronous search engine. `search` is non-blocking: providers run on worker threads
/// and publish incremental snapshots to an event queue.
pub struct SearchEngine {
    providers: Arc<Vec<Arc<dyn SearchProvider>>>,
    config: EngineConfig,
    generation: Arc<AtomicU64>,
    active: Mutex<Option<CancellationToken>>,
    queue: Arc<EventQueue>,
    wake: Option<WakeCallback>,
}

impl SearchEngine {
    /// Creates an engine. Providers with duplicate IDs are ignored after the first.
    pub fn new(
        providers: Vec<Arc<dyn SearchProvider>>,
        config: EngineConfig,
        wake: Option<WakeCallback>,
    ) -> Self {
        let mut seen = HashSet::new();
        let mut unique = Vec::with_capacity(providers.len());
        for provider in providers {
            if seen.insert(provider.id()) {
                unique.push(provider);
            }
        }
        Self {
            providers: Arc::new(unique),
            config,
            generation: Arc::new(AtomicU64::new(0)),
            active: Mutex::new(None),
            queue: Arc::new(EventQueue::new()),
            wake,
        }
    }

    /// Registered provider IDs in registration order.
    pub fn provider_ids(&self) -> Vec<ProviderId> {
        self.providers.iter().map(|p| p.id()).collect()
    }

    pub fn config(&self) -> EngineConfig {
        self.config
    }

    /// Latest query generation.
    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Cancels the active query and invalidates its generation without starting a new one.
    pub fn cancel_current(&self) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(previous) = active.take() {
            previous.cancel();
        }
        generation
    }

    /// Starts a new search, canceling and invalidating any previous one.
    ///
    /// Returns the generation ID assigned to this query. Events from older generations
    /// must be discarded by comparing `SearchEvent::generation()`.
    pub fn search(&self, raw_query: &str) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let token = {
            let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(previous) = active.take() {
                previous.cancel();
            }
            let token = CancellationToken::new();
            *active = Some(token.clone());
            token
        };

        let parsed = Arc::new(ParsedQuery::parse(raw_query));
        if parsed.is_empty() {
            return generation;
        }

        let eligible: Vec<Arc<dyn SearchProvider>> = self
            .providers
            .iter()
            .filter(|provider| provider.is_eligible(&parsed))
            .cloned()
            .collect();
        if eligible.is_empty() {
            self.emit(SearchEvent::Finished { generation });
            return generation;
        }

        let aggregator = Arc::new(Mutex::new(Aggregator::new(self.config.max_results)));
        let remaining = Arc::new(AtomicUsize::new(eligible.len()));

        for provider in eligible {
            let limit = provider.limit().min(self.config.per_provider_limit).max(1);
            let parsed = Arc::clone(&parsed);
            let token = token.clone();
            let aggregator = Arc::clone(&aggregator);
            let remaining_outer = Arc::clone(&remaining);
            let remaining_thread = Arc::clone(&remaining);
            let queue = Arc::clone(&self.queue);
            let wake = self.wake.clone();
            let generation_counter = Arc::clone(&self.generation);
            let provider_id = provider.id();
            let thread_name = format!("rutoys-search-{}", provider_id.as_str());

            let spawn_result = thread::Builder::new().name(thread_name).spawn(move || {
                let request = ProviderRequest {
                    query: &parsed,
                    limit,
                    cancel: &token,
                };
                let outcome = provider.search(&request);
                let is_current = generation_counter.load(Ordering::SeqCst) == generation
                    && !token.is_cancelled();
                if is_current {
                    match outcome {
                        Ok(results) => {
                            let batch: Vec<SearchResult> = results
                                .into_iter()
                                .filter(|r| r.provider == provider_id)
                                .collect();
                            let snapshot = aggregator
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .merge(batch);
                            queue.push_and_wake(
                                SearchEvent::Results {
                                    generation,
                                    results: snapshot,
                                },
                                wake.as_ref(),
                            );
                        }
                        Err(err) => {
                            queue.push_and_wake(
                                SearchEvent::ProviderFailed {
                                    generation,
                                    provider: provider_id,
                                    message: err.message,
                                },
                                wake.as_ref(),
                            );
                        }
                    }
                }
                if remaining_thread.fetch_sub(1, Ordering::AcqRel) == 1
                    && generation_counter.load(Ordering::SeqCst) == generation
                {
                    queue.push_and_wake(SearchEvent::Finished { generation }, wake.as_ref());
                }
            });

            if let Err(err) = spawn_result {
                warn!(
                    provider = provider_id.as_str(),
                    error = %err,
                    "Failed to spawn search provider thread"
                );
                self.queue.push_and_wake(
                    SearchEvent::ProviderFailed {
                        generation,
                        provider: provider_id,
                        message: format!("failed to spawn provider thread: {err}"),
                    },
                    self.wake.as_ref(),
                );
                if remaining_outer.fetch_sub(1, Ordering::AcqRel) == 1 {
                    self.emit(SearchEvent::Finished { generation });
                }
            }
        }

        generation
    }

    /// Removes and returns all queued events. Called by the UI thread after a wake.
    pub fn drain_events(&self) -> Vec<SearchEvent> {
        self.queue.drain()
    }

    /// Blocks until the next event arrives or `timeout` elapses.
    pub fn wait_for_event(&self, timeout: Duration) -> Option<SearchEvent> {
        self.queue.wait_next(timeout)
    }

    fn emit(&self, event: SearchEvent) {
        self.queue.push_and_wake(event, self.wake.as_ref());
    }
}

impl Drop for SearchEngine {
    fn drop(&mut self) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(token) = active.take() {
            token.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::provider::ProviderError;
    use crate::search::result::{Action, ResultKind};

    struct MockProvider {
        id: ProviderId,
        eligible: bool,
        delay: Duration,
        results: Vec<SearchResult>,
        fail: bool,
    }

    impl MockProvider {
        fn new(id: ProviderId, results: Vec<SearchResult>) -> Self {
            Self {
                id,
                eligible: true,
                delay: Duration::ZERO,
                results,
                fail: false,
            }
        }
    }

    impl SearchProvider for MockProvider {
        fn id(&self) -> ProviderId {
            self.id
        }

        fn display_name(&self) -> &'static str {
            "Mock"
        }

        fn is_eligible(&self, _query: &ParsedQuery) -> bool {
            self.eligible
        }

        fn search(
            &self,
            _request: &ProviderRequest<'_>,
        ) -> Result<Vec<SearchResult>, ProviderError> {
            if !self.delay.is_zero() {
                thread::sleep(self.delay);
            }
            if self.fail {
                return Err(ProviderError::new("mock failure"));
            }
            Ok(self.results.clone())
        }
    }

    fn mock_result(provider: ProviderId, key: &str, score: f32) -> SearchResult {
        SearchResult::new(
            provider,
            key,
            key,
            "",
            ResultKind::Application,
            score,
            Action::None,
        )
    }

    fn collect_until_finished(engine: &SearchEngine, generation: u64) -> Vec<SearchEvent> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut events = Vec::new();
        while Instant::now() < deadline {
            if let Some(event) = engine.wait_for_event(Duration::from_millis(100)) {
                let done = matches!(
                    event,
                    SearchEvent::Finished { generation: g } if g == generation
                );
                events.push(event);
                if done {
                    break;
                }
            }
        }
        events
    }

    #[test]
    fn registration_deduplicates_provider_ids() {
        let p1 = Arc::new(MockProvider::new(ProviderId("test"), vec![]));
        let p2 = Arc::new(MockProvider::new(ProviderId("test"), vec![]));
        let p3 = Arc::new(MockProvider::new(ProviderId("other"), vec![]));
        let engine = SearchEngine::new(vec![p1, p2, p3], EngineConfig::default(), None);
        assert_eq!(
            engine.provider_ids(),
            vec![ProviderId("test"), ProviderId("other")]
        );
    }

    #[test]
    fn deduplicates_results_and_caps_total() {
        let results = vec![
            mock_result(ProviderId("test"), "same", 0.4),
            mock_result(ProviderId("test"), "same", 0.9),
            mock_result(ProviderId("test"), "a", 0.8),
            mock_result(ProviderId("test"), "b", 0.7),
        ];
        let engine = SearchEngine::new(
            vec![Arc::new(MockProvider::new(ProviderId("test"), results))],
            EngineConfig {
                max_results: 2,
                per_provider_limit: 8,
            },
            None,
        );
        let generation = engine.search("x");
        let events = collect_until_finished(&engine, generation);
        let snapshot = events
            .iter()
            .find_map(|e| match e {
                SearchEvent::Results { results, .. } => Some(results.clone()),
                _ => None,
            })
            .expect("results event");
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0].id.key.as_ref(), "same");
        assert_eq!(snapshot[0].score, 0.9);
        assert_eq!(snapshot[1].id.key.as_ref(), "a");
    }

    #[test]
    fn provider_failure_does_not_block_other_providers() {
        let mut failing = MockProvider::new(ProviderId("bad"), vec![]);
        failing.fail = true;
        let good = MockProvider::new(
            ProviderId("good"),
            vec![mock_result(ProviderId("good"), "ok", 0.5)],
        );
        let engine = SearchEngine::new(
            vec![Arc::new(failing), Arc::new(good)],
            EngineConfig::default(),
            None,
        );
        let generation = engine.search("x");
        let events = collect_until_finished(&engine, generation);
        assert!(events.iter().any(|e| matches!(
            e,
            SearchEvent::ProviderFailed { provider, .. } if provider.0 == "bad"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            SearchEvent::Results { results, .. } if results.iter().any(|r| r.id.key.as_ref() == "ok")
        )));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SearchEvent::Finished { .. }))
        );
    }

    #[test]
    fn providers_execute_concurrently() {
        use std::sync::Barrier;

        struct BarrierProvider {
            id: ProviderId,
            barrier: Arc<Barrier>,
            reached: Arc<AtomicUsize>,
        }
        impl SearchProvider for BarrierProvider {
            fn id(&self) -> ProviderId {
                self.id
            }
            fn display_name(&self) -> &'static str {
                "Barrier"
            }
            fn is_eligible(&self, _query: &ParsedQuery) -> bool {
                true
            }
            fn search(
                &self,
                _request: &ProviderRequest<'_>,
            ) -> Result<Vec<SearchResult>, ProviderError> {
                self.reached.fetch_add(1, Ordering::SeqCst);
                // Would deadlock if the engine ran providers sequentially.
                self.barrier.wait();
                Ok(vec![])
            }
        }

        let barrier = Arc::new(Barrier::new(2));
        let reached = Arc::new(AtomicUsize::new(0));
        let p1 = Arc::new(BarrierProvider {
            id: ProviderId("one"),
            barrier: Arc::clone(&barrier),
            reached: Arc::clone(&reached),
        });
        let p2 = Arc::new(BarrierProvider {
            id: ProviderId("two"),
            barrier: Arc::clone(&barrier),
            reached: Arc::clone(&reached),
        });
        let engine = SearchEngine::new(vec![p1, p2], EngineConfig::default(), None);
        let generation = engine.search("x");
        let events = collect_until_finished(&engine, generation);
        assert_eq!(reached.load(Ordering::SeqCst), 2);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SearchEvent::Finished { .. }))
        );
    }

    #[test]
    fn new_query_cancels_previous_provider_work() {
        use std::sync::atomic::AtomicBool;

        struct SlowProvider {
            started: Arc<AtomicBool>,
            saw_cancel: Arc<AtomicBool>,
        }
        impl SearchProvider for SlowProvider {
            fn id(&self) -> ProviderId {
                ProviderId("slow")
            }
            fn display_name(&self) -> &'static str {
                "Slow"
            }
            fn is_eligible(&self, query: &ParsedQuery) -> bool {
                query.normalized() == "slow"
            }
            fn search(
                &self,
                request: &ProviderRequest<'_>,
            ) -> Result<Vec<SearchResult>, ProviderError> {
                self.started.store(true, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < deadline {
                    if request.cancel.is_cancelled() {
                        self.saw_cancel.store(true, Ordering::SeqCst);
                        return Err(ProviderError::new("cancelled"));
                    }
                    thread::sleep(Duration::from_millis(2));
                }
                Ok(vec![mock_result(ProviderId("slow"), "late", 1.0)])
            }
        }

        let started = Arc::new(AtomicBool::new(false));
        let saw_cancel = Arc::new(AtomicBool::new(false));
        let engine = SearchEngine::new(
            vec![Arc::new(SlowProvider {
                started: Arc::clone(&started),
                saw_cancel: Arc::clone(&saw_cancel),
            })],
            EngineConfig::default(),
            None,
        );
        let first_gen = engine.search("slow");
        let wait_start = Instant::now();
        while !started.load(Ordering::SeqCst) && wait_start.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(started.load(Ordering::SeqCst));

        let second_gen = engine.search("other");
        assert!(second_gen > first_gen);
        let wait_cancel = Instant::now();
        while !saw_cancel.load(Ordering::SeqCst) && wait_cancel.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            saw_cancel.load(Ordering::SeqCst),
            "old provider must observe cancellation"
        );

        // No results or errors from the canceled generation should be emitted.
        let events = collect_until_finished(&engine, second_gen);
        assert!(
            events.iter().all(|e| e.generation() == second_gen),
            "stale generation events leaked: {events:?}"
        );
    }

    #[test]
    fn empty_query_invalidates_generation_without_events() {
        let engine = SearchEngine::new(vec![], EngineConfig::default(), None);
        let g1 = engine.search("hello");
        // No providers are registered, so the engine finishes immediately.
        assert!(engine.drain_events().iter().any(|e| matches!(
            e,
            SearchEvent::Finished { generation } if *generation == g1
        )));
        let g2 = engine.search("   ");
        assert!(g2 > g1);
        assert!(engine.drain_events().is_empty());
    }
}
