use super::{AppError, CachedGeometryPayload, GeometryCache, Result};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

type Payload = Arc<CachedGeometryPayload>;
type Flight = Arc<OnceLock<Result<Payload>>>;

pub(super) struct GeometryLoader(Mutex<State>);

struct State {
    cache: GeometryCache,
    pending: HashMap<String, Flight>,
}

struct Registration<'a> {
    loader: &'a GeometryLoader,
    key: &'a str,
    flight: Flight,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        let mut state = self.loader.0.lock().unwrap_or_else(|e| e.into_inner());
        // Completed waiters retain their own Arc even after eviction. On unwind,
        // OnceLock lets another registered caller take over initialization.
        if (self.flight.get().is_some() || Arc::strong_count(&self.flight) == 2)
            && state
                .pending
                .get(self.key)
                .is_some_and(|f| Arc::ptr_eq(f, &self.flight))
        {
            state.pending.remove(self.key);
        }
    }
}

impl GeometryLoader {
    pub(super) fn new(bytes: usize) -> Self {
        Self(Mutex::new(State {
            cache: GeometryCache::new(bytes),
            pending: HashMap::new(),
        }))
    }

    pub(super) fn load(
        &self,
        key: &str,
        build: impl FnOnce() -> Result<Payload>,
    ) -> Result<Payload> {
        let flight = {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = state.cache.get(key) {
                return Ok(hit);
            }
            state.pending.entry(key.to_owned()).or_default().clone()
        };
        let registration = Registration {
            loader: self,
            key,
            flight,
        };
        let mut original = None;
        let result = registration.flight.get_or_init(|| {
            let payload = build().map_err(|error| {
                let shared = copy_error(&error);
                original = Some(error);
                shared
            })?;
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cache
                .insert(key, payload.clone());
            Ok(payload)
        });
        result
            .as_ref()
            .cloned()
            .map_err(|e| original.unwrap_or_else(|| copy_error(e)))
    }
}

// Preserve validation errors for every caller. Non-cloneable storage errors
// keep their source on the builder and remain server errors for waiters.
fn copy_error(error: &AppError) -> AppError {
    match error {
        AppError::Domain(s) => AppError::Domain(s.clone()),
        AppError::InvalidInput(s) => AppError::InvalidInput(s.clone()),
        AppError::Io(e) => AppError::Io(std::io::Error::new(e.kind(), e.to_string())),
        e => AppError::Io(std::io::Error::other(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    const MIB: usize = 1024 * 1024;

    fn payload(size: usize) -> Payload {
        Arc::new(CachedGeometryPayload {
            geometry_hash: String::new(),
            engine: String::new(),
            unit_system: String::new(),
            flow_unit: String::new(),
            headloss_or_routing: String::new(),
            coord_mode: crate::network_view::CoordMode::SyntheticLayout,
            coord_note: String::new(),
            bounds: [[0.; 2]; 2],
            node_count: 0,
            link_count: 0,
            node_ids: vec![],
            link_ids: vec![],
            allow_extra_result_elements: false,
            sections: vec![],
            payload: vec![0; size],
        })
    }

    fn wave(loader: &GeometryLoader, fail: bool) {
        let calls = AtomicUsize::new(0);
        let expected = payload(MIB + 1);
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let result = loader.load("a", || {
                        assert_eq!(calls.fetch_add(1, Ordering::Relaxed), 0);
                        let start = Instant::now();
                        // Map plus all four callers, independent of scheduling.
                        while Arc::strong_count(&loader.0.lock().unwrap().pending["a"]) < 5 {
                            assert!(start.elapsed() < Duration::from_secs(10));
                            thread::yield_now();
                        }
                        if fail {
                            Err(AppError::InvalidInput("bad document".into()))
                        } else {
                            Ok(expected.clone())
                        }
                    });
                    if fail {
                        assert!(
                            matches!(result, Err(AppError::InvalidInput(s)) if s == "bad document")
                        );
                    } else {
                        assert!(Arc::ptr_eq(&result.unwrap(), &expected));
                    }
                });
            }
        });
        assert_eq!(calls.into_inner(), 1);
        assert!(loader.0.lock().unwrap().pending.is_empty());
    }

    #[test]
    fn failure_wakes_waiters_and_oversized_retry_is_shared_but_not_cached() {
        let loader = GeometryLoader::new(MIB);
        wave(&loader, true);
        wave(&loader, false);
        assert!(loader.0.lock().unwrap().cache.get("a").is_none());
    }

    #[test]
    fn other_document_can_finish_during_build_and_eviction_preserves_readers() {
        let loader = GeometryLoader::new(MIB);
        let (tx, rx) = std::sync::mpsc::channel();
        let (done, ready) = std::sync::mpsc::channel();
        let a = thread::scope(|scope| {
            let other = &loader;
            scope.spawn(move || {
                rx.recv_timeout(Duration::from_secs(10)).unwrap();
                done.send(other.load("b", || Ok(payload(MIB))).unwrap())
                    .unwrap();
            });
            loader
                .load("a", || {
                    tx.send(()).unwrap();
                    let pinned = ready.recv_timeout(Duration::from_secs(10)).unwrap();
                    assert!(Arc::ptr_eq(&pinned, &loader.load("b", || panic!())?));
                    Ok(payload(MIB))
                })
                .unwrap()
        });
        assert!(Arc::ptr_eq(&a, &loader.load("a", || panic!()).unwrap()));
        assert!(loader.0.lock().unwrap().cache.get("b").is_none());
        loader.load("b", || Ok(payload(MIB))).unwrap();
        assert_eq!(a.payload.len(), MIB);
        assert!(loader.0.lock().unwrap().cache.get("a").is_none());
    }

    #[test]
    fn unwinding_builder_releases_registration() {
        let loader = GeometryLoader::new(MIB);
        assert!(std::panic::catch_unwind(|| loader.load("a", || panic!())).is_err());
        assert!(loader.0.lock().unwrap().pending.is_empty());
        loader.load("a", || Ok(payload(1))).unwrap();
    }
}
