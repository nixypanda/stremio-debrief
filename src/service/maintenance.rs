use super::*;

impl<B: DownloadBackend> Inner<B> {
    pub(super) async fn record_playback(
        self: &Arc<Self>,
        descriptor: &PlayDescriptor,
    ) -> Result<(), ServiceError> {
        let inner = self.clone();
        let descriptor = descriptor.clone();
        self.detached(async move { inner.record_playback_locked(&descriptor).await })
            .await
    }

    async fn record_playback_locked(
        &self,
        descriptor: &PlayDescriptor,
    ) -> Result<(), ServiceError> {
        let Some(prefetch_config) = self.config.prefetch() else {
            return Ok(());
        };
        let _mutation = self.mutation.lock().await;
        let current = {
            let state = self.lock();
            state
                .prefetch
                .as_ref()
                .map(|prefetch| prefetch.cursor().clone())
        };
        let (cursor, moved) =
            match prefetch::on_play(current.as_ref(), descriptor, Some(prefetch_config)) {
                CursorChange::Unchanged => (current, false),
                CursorChange::Cleared => (None, true),
                CursorChange::Moved(cursor) => (Some(cursor), true),
            };
        if moved {
            {
                let mut state = self.lock();
                state.prefetch_generation += 1;
                state.prefetch = cursor
                    .clone()
                    .map(|cursor| Prefetch::new(cursor, prefetch_config.ahead));
            }
            self.cancel_obsolete_locked(cursor.as_ref()).await?;
            self.store.save_cursor(cursor.as_ref()).await?;
        }
        self.wake_prefetch();
        Ok(())
    }

    async fn cancel_obsolete_locked(
        &self,
        cursor: Option<&PlaybackCursor>,
    ) -> Result<(), ServiceError> {
        let entries = self.entries();
        let backend_files: Vec<BackendFileStatus> = match self.backend.status().await {
            Ok(statuses) => statuses
                .into_iter()
                .flat_map(|torrent| torrent.files)
                .collect(),
            Err(error) => {
                tracing::warn!(%error, "prefetch cancel status");
                return Ok(());
            }
        };
        for action in prefetch::obsolete_prefetches(&entries, cursor, &backend_files) {
            match action {
                Action::MarkComplete(key) => {
                    self.set_progress(key, FileProgress::Complete).await?;
                }
                Action::DropFile(key) => self.drop_file_locked(key).await?,
                _ => {}
            }
        }
        Ok(())
    }

    async fn try_prefetch_select(
        self: &Arc<Self>,
        candidate: &PlayDescriptor,
        parent: &Episode,
        generation: u64,
    ) -> TryResult {
        let Ok(ready) = self.ensure_ready(&candidate.torrent).await else {
            return TryResult::Answered(false);
        };
        let _mutation = self.mutation.lock().await;
        {
            let state = self.lock();
            if state.prefetch_generation != generation || self.closing() {
                return TryResult::Stale;
            }
            let hash = candidate.torrent.hash;
            if state.slot(hash).is_some_and(|slot| slot.eviction.is_some()) || state.paused(hash) {
                return TryResult::Answered(false);
            }
        }
        let Ok(chosen) = ready.layout.choose(&candidate.torrent.choice) else {
            return TryResult::Answered(false);
        };
        let intent = Intent::Prefetch {
            parent: parent.clone(),
        };
        let selected = self
            .select_file_locked(candidate, &chosen, &ready.reference, intent.clone(), intent)
            .await;
        let answered = selected.is_ok();
        if let Ok(guard) = selected {
            drop(guard);
        }
        TryResult::Answered(answered)
    }

    pub(super) async fn maintenance_loop(self: Arc<Self>) {
        let period = self.config.maintenance_interval();
        let mut shutdown = self.shutdown.subscribe();
        if *shutdown.borrow() {
            return;
        }
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = shutdown.changed() => return,
            }
            if *shutdown.borrow() {
                return;
            }
            if let Err(error) = self.maintenance_tick().await {
                tracing::warn!(%error, "maintenance");
            }
        }
    }

    fn observe_statuses(&self, statuses: &[BackendTorrentStatus]) -> HashSet<InfoHash> {
        let mut state = self.lock();
        let reported: HashMap<InfoHash, TorrentPhase> = statuses
            .iter()
            .map(|status| (status.hash, status.phase))
            .collect();
        for (hash, slot) in state.slots.iter_mut() {
            match reported.get(hash) {
                Some(TorrentPhase::Verifying) => {
                    if let Some(layout) = slot.phase.layout().cloned() {
                        slot.phase = SlotPhase::Verifying(layout);
                    }
                }
                Some(TorrentPhase::Ready) => {
                    if let Some(layout) = slot.phase.layout().cloned() {
                        slot.phase = SlotPhase::Ready(layout);
                    }
                }
                Some(TorrentPhase::Metadata) => slot.phase = SlotPhase::Unknown,
                None => {}
            }
        }
        state
            .slots
            .values()
            .filter_map(|slot| {
                let entry = slot.entry.as_ref()?;
                (entry.run() == RunState::Active && slot.phase.layout().is_some())
                    .then(|| entry.hash())
            })
            .collect()
    }

    async fn maintenance_tick(self: &Arc<Self>) -> Result<(), ServiceError> {
        if self.closing() {
            return Ok(());
        }
        struct Running<'a>(&'a AtomicBool);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        self.maintenance_running.store(true, Ordering::SeqCst);
        let _running = Running(&self.maintenance_running);
        let _mutation = self.mutation.lock().await;
        let statuses = match self.backend.status().await {
            Ok(statuses) => {
                if self.backend_down.swap(false, Ordering::SeqCst) {
                    tracing::info!("backend reachable again");
                }
                statuses
            }
            Err(error) => {
                if !self.backend_down.swap(true, Ordering::SeqCst) {
                    tracing::warn!(%error, "maintenance status");
                }
                return Ok(());
            }
        };
        let at = now();
        let idle_release = self.config.idle_release();
        let ready = self.observe_statuses(&statuses);
        let orphans: Vec<InfoHash> = {
            let mut state = self.lock();
            let mut orphans = Vec::new();
            for hash in statuses.iter().map(|status| status.hash) {
                match cache::orphan_decision(
                    state.tracked(hash),
                    state.access(hash),
                    at,
                    idle_release,
                ) {
                    cache::OrphanDecision::Reclaim => orphans.push(hash),
                    cache::OrphanDecision::Observe => {
                        state.slot_mut(hash).live_access = Some(at);
                    }
                    cache::OrphanDecision::Tracked | cache::OrphanDecision::Wait => {}
                }
            }
            orphans
        };
        for hash in orphans {
            let Some(gate) = EvictionGate::close(self.live.clone(), hash) else {
                continue;
            };
            let still_orphan = {
                let state = self.lock();
                cache::orphan_decision(
                    state.entry(hash).is_some(),
                    state.access(hash),
                    at,
                    idle_release,
                ) == cache::OrphanDecision::Reclaim
            };
            if !still_orphan {
                drop(gate);
                continue;
            }
            match self.backend.remove(&BackendRef::new(hash), false).await {
                Ok(()) | Err(BackendError::NotFound) => {
                    if let Some(slot) = self.lock().slots.get_mut(&hash) {
                        slot.forget_ready();
                        slot.direct_access = None;
                    }
                }
                Err(error) => tracing::warn!(%error, "maintenance orphan"),
            }
            drop(gate);
        }
        let entries = self.entries();
        let backend_files: Vec<BackendFileStatus> = statuses
            .iter()
            .filter(|status| ready.contains(&status.hash))
            .flat_map(|status| status.files.clone())
            .collect();
        let usage = match self.free_space() {
            Ok(free) => DiskUsage { free },
            Err(error) => {
                tracing::warn!(%error, "maintenance disk");
                return Ok(());
            }
        };
        let (live, protect) = {
            let state = self.lock();
            (live_snapshot(&state), protect(&state))
        };
        let actions = cache::maintain(
            &entries,
            &live,
            &backend_files,
            &protect,
            usage,
            self.config.limits(),
            idle_release,
            at,
        );
        for action in &actions {
            match action {
                Action::MarkComplete(key) => {
                    if let Err(error) = self.set_progress(*key, FileProgress::Complete).await {
                        tracing::warn!(%error, "maintenance mark");
                    }
                }
                Action::Fail(key, reason) => {
                    if let Err(error) = self
                        .set_progress(*key, FileProgress::Failed(reason.clone()))
                        .await
                    {
                        tracing::warn!(%error, "maintenance fail");
                    }
                }
                Action::Demote(key) => {
                    if let Err(error) = self.set_intent(*key, Intent::Playback).await {
                        tracing::warn!(%error, "maintenance demote");
                    }
                }
                _ => {}
            }
        }
        for action in actions {
            match action {
                Action::Park(hash) => {
                    match self.backend.stop(&BackendRef::new(hash)).await {
                        Ok(()) | Err(BackendError::NotFound) => {}
                        Err(error) => tracing::warn!(%error, "park"),
                    }
                    if let Some(slot) = self.lock().slots.get_mut(&hash) {
                        slot.forget_access();
                    }
                }
                Action::Evict(hash) => {
                    if let Err(error) = self.evict_locked(hash, EvictMode::Automatic).await {
                        tracing::warn!(%error, "maintenance evict");
                    }
                }
                Action::DropFile(key) => {
                    if let Err(error) = self.drop_file_locked(key).await {
                        tracing::warn!(%error, "maintenance drop");
                    }
                }
                Action::StopAll(hash) => match self.backend.stop(&BackendRef::new(hash)).await {
                    Ok(()) | Err(BackendError::NotFound) => {}
                    Err(error) => tracing::warn!(%error, "maintenance stop"),
                },
                Action::WakePrefetch => self.wake_prefetch(),
                _ => {}
            }
        }
        {
            let mut state = self.lock();
            for slot in state.slots.values_mut() {
                if slot.readers == 0
                    && slot
                        .direct_access
                        .is_some_and(|stamp| at.since(stamp) > idle_release)
                {
                    slot.direct_access = None;
                }
            }
            state.slots.retain(|_, slot| !slot.is_empty());
        }
        Ok(())
    }

    fn prefetch_update<T>(
        &self,
        generation: u64,
        update: impl FnOnce(&mut LiveState) -> Option<T>,
    ) -> Option<T> {
        let mut state = self.lock();
        if state.prefetch_generation != generation {
            return None;
        }
        update(&mut state)
    }

    pub(super) async fn prefetch_loop(self: Arc<Self>) {
        let mut shutdown = self.shutdown.subscribe();
        if *shutdown.borrow() {
            return;
        }
        loop {
            if *shutdown.borrow() {
                return;
            }
            let Some((generation, cursor)) = ({
                let state = self.lock();
                state
                    .prefetch
                    .as_ref()
                    .map(|prefetch| (state.prefetch_generation, prefetch.cursor().clone()))
            }) else {
                tokio::select! {
                    _ = self.prefetch_wake.notified() => {}
                    _ = shutdown.changed() => {}
                }
                continue;
            };
            let meta_sources = self
                .addons
                .meta_sources(&cursor.kind, cursor.episode.series.as_str())
                .await;
            let Some(step) = self.prefetch_update(generation, |state| {
                let entries = entries_snapshot(state);
                Some(
                    state
                        .prefetch
                        .as_mut()?
                        .step(&entries, &meta_sources, now()),
                )
            }) else {
                continue;
            };
            match step {
                PrefetchStep::RetryAt(at) => {
                    let delay = at.since(now());
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = self.prefetch_wake.notified() => {}
                        _ = shutdown.changed() => return,
                    }
                }
                PrefetchStep::NeedMeta { source } => {
                    let meta = self
                        .addons
                        .meta(&source, &cursor.kind, cursor.episode.series.as_str())
                        .await;
                    let update = self
                        .prefetch_update(generation, |state| {
                            let prefetch = state.prefetch.as_mut()?;
                            prefetch.on_meta(&source, meta.as_ref().ok());
                            Some(prefetch.take_cursor_update())
                        })
                        .flatten();
                    if let Some(cursor) = update {
                        let _mutation = self.mutation.lock().await;
                        let stale = self.lock().prefetch_generation != generation;
                        if !stale && let Err(error) = self.store.save_cursor(Some(&cursor)).await {
                            tracing::warn!(%error, "prefetch cursor");
                        }
                    }
                }
                PrefetchStep::NeedStreams { episode } => {
                    let content = ContentRef {
                        kind: cursor.kind.clone(),
                        id: episode.clone(),
                    };
                    let descriptors: Vec<PlayDescriptor> = self
                        .streams_listing(&content)
                        .await
                        .into_iter()
                        .map(|offer| offer.link)
                        .collect();
                    self.prefetch_update(generation, |state| {
                        state
                            .prefetch
                            .as_mut()
                            .map(|prefetch| prefetch.on_streams(&episode, Some(descriptors)))
                    });
                }
                PrefetchStep::NeedLayout { candidate } => {
                    let layout = self
                        .ensure_ready(&candidate.torrent)
                        .await
                        .ok()
                        .map(|ready| ready.layout);
                    self.prefetch_update(generation, |state| {
                        state
                            .prefetch
                            .as_mut()
                            .map(|prefetch| prefetch.on_layout(&candidate, layout.as_ref()))
                    });
                }
                PrefetchStep::Try { candidate, parent } => {
                    match self
                        .try_prefetch_select(&candidate, &parent, generation)
                        .await
                    {
                        TryResult::Stale => {}
                        TryResult::Answered(ok) => {
                            self.prefetch_update(generation, |state| {
                                state
                                    .prefetch
                                    .as_mut()
                                    .map(|prefetch| prefetch.on_selected(&candidate, ok))
                            });
                        }
                    }
                }
            }
        }
    }
}
