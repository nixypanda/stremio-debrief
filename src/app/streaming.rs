use super::*;
use crate::infra::backends::BackendStream;

impl<B: DownloadBackend> Inner<B> {
    pub(super) fn spawn_direct_producer(
        self: &Arc<Self>,
        mut handle: tokio::fs::File,
        range: RangeRequest,
        guard: LeaseGuard,
        key: FileKey,
    ) -> PlayStream {
        let (sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);
        let (start, end) = range_bounds(&range);
        let inner = self.clone();
        self.spawn(async move {
            let outcome = async {
                handle.seek(SeekFrom::Start(start)).await?;
                let mut remaining = end - start + 1;
                let mut buffer = vec![0u8; CHUNK];
                while remaining > 0 {
                    if sender.is_closed() {
                        return Ok(());
                    }
                    if inner.closing() {
                        return Err(std::io::Error::other("shutting down"));
                    }
                    let take = CHUNK.min(remaining as usize);
                    let slice = &mut buffer[..take];
                    handle.read_exact(slice).await?;
                    if !inner
                        .send_chunk(&sender, Ok(axum::body::Bytes::copy_from_slice(slice)))
                        .await
                    {
                        return Ok(());
                    }
                    remaining -= take as u64;
                }
                Ok(())
            }
            .await;
            if let Err(error) = outcome {
                let _ = inner.send_chunk(&sender, Err(error)).await;
            }
            drop(guard);
            inner.touch_after_stream(key).await;
        });
        PlayStream::new(receiver, end - start + 1)
    }

    pub(super) fn spawn_backend_producer(
        self: &Arc<Self>,
        hash: InfoHash,
        reference: BackendRef,
        chosen: ChosenFile,
        path: PathBuf,
        range: RangeRequest,
        guard: LeaseGuard,
    ) -> PlayStream {
        let (sender, receiver) = mpsc::channel(CHANNEL_CAPACITY);
        let (start, end) = range_bounds(&range);
        let inner = self.clone();
        self.spawn(async move {
            if inner.closing() || sender.is_closed() {
                return;
            }
            let mut shutdown = inner.shutdown.subscribe();
            let opened = tokio::select! {
                opened = inner.backend.open_stream(&reference, &chosen, start) => Some(opened),
                _ = sender.closed() => None,
                _ = shutdown.wait_for(|value| *value) => None,
            };
            let Some(opened) = opened else {
                return;
            };
            match opened {
                Ok(Some(stream)) => {
                    inner
                        .stream_producer(hash, reference, chosen, stream, range, sender)
                        .await;
                }
                Ok(None) => {
                    inner
                        .backend_producer(hash, reference, chosen, path, range, sender)
                        .await;
                }
                Err(BackendError::NotFound) => {
                    inner.clear_ready(hash);
                    inner.send_error(&sender, "torrent stopped").await;
                }
                Err(error) => {
                    inner.send_error(&sender, error.to_string()).await;
                }
            }
            drop(guard);
        });
        PlayStream::new(receiver, end - start + 1)
    }

    async fn backend_producer(
        self: &Arc<Self>,
        hash: InfoHash,
        reference: BackendRef,
        chosen: ChosenFile,
        path: PathBuf,
        range: RangeRequest,
        sender: ChunkSender,
    ) {
        let (start, end) = range_bounds(&range);
        let mut position = start;
        let mut file: Option<tokio::fs::File> = None;
        let mut piece_map: Option<PieceMap> = None;
        let mut backoff = MIN_BACKOFF;
        let mut last_status: Option<tokio::time::Instant> = None;
        let mut stopped_since: Option<tokio::time::Instant> = None;
        while position <= end {
            if sender.is_closed() {
                return;
            }
            if self.closing() {
                self.send_error(&sender, "shutting down").await;
                return;
            }
            let mut available = piece_map
                .as_ref()
                .map_or(0, |map| map.readable_from(position, end));
            if available == 0 {
                match self.backend.availability(&reference, &chosen).await {
                    Ok(Availability::Complete) => available = end - position + 1,
                    Ok(Availability::Pieces(map)) => {
                        available = map.readable_from(position, end);
                        piece_map = Some(map);
                    }
                    Ok(Availability::Opaque { done: true }) => available = end - position + 1,
                    Ok(Availability::Opaque { done: false }) => available = 0,
                    Err(BackendError::NotFound) => {
                        self.clear_ready(hash);
                        self.send_error(&sender, "torrent stopped").await;
                        return;
                    }
                    Err(error) => {
                        self.send_error(&sender, error.to_string()).await;
                        return;
                    }
                }
            }
            if available == 0 {
                let due = last_status.is_none_or(|at| at.elapsed() >= MAX_BACKOFF);
                if due {
                    last_status = Some(tokio::time::Instant::now());
                    if self
                        .stopped_or_gone(hash, &sender, &mut stopped_since)
                        .await
                    {
                        return;
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    _ = sender.closed() => return,
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
            backoff = MIN_BACKOFF;
            stopped_since = None;
            if file.is_none() {
                match self
                    .open_backend_file(hash, &reference, &chosen, path.clone(), &sender)
                    .await
                {
                    Ok(opened) => file = Some(opened),
                    Err(()) => return,
                }
            }
            let Some(handle) = file.as_mut() else {
                return;
            };
            let take = available.min(end - position + 1).min(CHUNK as u64);
            let mut buffer = vec![0u8; take as usize];
            let read = async {
                handle.seek(SeekFrom::Start(position)).await?;
                handle.read_exact(&mut buffer).await
            }
            .await;
            if let Err(error) = read {
                let _ = self.send_chunk(&sender, Err(error)).await;
                return;
            }
            if !self
                .send_chunk(&sender, Ok(axum::body::Bytes::from(buffer)))
                .await
            {
                return;
            }
            position += take;
        }
        self.mark_complete_if_backend_done(hash, &reference, &chosen)
            .await;
    }

    async fn stopped_or_gone(
        &self,
        hash: InfoHash,
        sender: &ChunkSender,
        stopped_since: &mut Option<tokio::time::Instant>,
    ) -> bool {
        let Ok(statuses) = self.backend.status().await else {
            return false;
        };
        match statuses.iter().find(|status| status.hash == hash) {
            None => {
                self.clear_ready(hash);
                let _ = sender
                    .send(Err(std::io::Error::other("torrent stopped")))
                    .await;
                true
            }
            Some(status) if status.stopped => {
                let since = stopped_since.get_or_insert_with(tokio::time::Instant::now);
                if since.elapsed() >= STOPPED_GRACE {
                    self.clear_ready(hash);
                    let _ = sender
                        .send(Err(std::io::Error::other("torrent stopped")))
                        .await;
                    true
                } else {
                    false
                }
            }
            Some(_) => {
                *stopped_since = None;
                false
            }
        }
    }

    async fn stream_producer(
        self: &Arc<Self>,
        hash: InfoHash,
        reference: BackendRef,
        chosen: ChosenFile,
        mut stream: BackendStream,
        range: RangeRequest,
        sender: ChunkSender,
    ) {
        enum Step {
            Read(std::io::Result<usize>),
            Closed,
            Tick,
        }
        let (start, end) = range_bounds(&range);
        let mut remaining = end - start + 1;
        let mut buffer = vec![0u8; CHUNK];
        let mut stopped_since: Option<tokio::time::Instant> = None;
        let mut tick = tokio::time::interval(MAX_BACKOFF);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut delivered = 0u64;
        let mut progress_at_tick = 0u64;
        while remaining > 0 {
            if sender.is_closed() {
                return;
            }
            if self.closing() {
                self.send_error(&sender, "shutting down").await;
                return;
            }
            let take = CHUNK.min(remaining as usize);
            let step = tokio::select! {
                result = stream.read(&mut buffer[..take]) => Step::Read(result),
                _ = sender.closed() => Step::Closed,
                _ = tick.tick() => Step::Tick,
            };
            match step {
                Step::Read(Ok(0)) => {
                    self.send_error(&sender, "stream ended early").await;
                    return;
                }
                Step::Read(Ok(count)) => {
                    let bytes = axum::body::Bytes::copy_from_slice(&buffer[..count]);
                    if !self.send_chunk(&sender, Ok(bytes)).await {
                        return;
                    }
                    remaining -= count as u64;
                    delivered += count as u64;
                    stopped_since = None;
                }
                Step::Read(Err(error)) => {
                    let _ = self.send_chunk(&sender, Err(error)).await;
                    return;
                }
                Step::Closed => return,
                Step::Tick => {
                    if self.closing() {
                        self.send_error(&sender, "shutting down").await;
                        return;
                    }
                    if delivered > progress_at_tick {
                        progress_at_tick = delivered;
                        stopped_since = None;
                    } else if self
                        .stopped_or_gone(hash, &sender, &mut stopped_since)
                        .await
                    {
                        return;
                    }
                }
            }
        }
        self.mark_complete_if_backend_done(hash, &reference, &chosen)
            .await;
    }

    async fn open_backend_file(
        &self,
        hash: InfoHash,
        reference: &BackendRef,
        chosen: &ChosenFile,
        first: PathBuf,
        sender: &ChunkSender,
    ) -> Result<tokio::fs::File, ()> {
        let mut candidate = Some(first);
        let mut delay = MIN_BACKOFF;
        loop {
            if self.closing() || sender.is_closed() {
                return Err(());
            }
            let path = match candidate.take() {
                Some(path) => path,
                None => match self.backend.locate(reference, chosen).await {
                    Ok(Locator::LocalPath(found)) => found,
                    Ok(Locator::Http(_) | Locator::Redirect(_)) => {
                        self.send_error(sender, "unsupported locator").await;
                        return Err(());
                    }
                    Err(BackendError::NotFound) => {
                        self.clear_ready(hash);
                        self.send_error(sender, "torrent stopped").await;
                        return Err(());
                    }
                    Err(error) => {
                        self.send_error(sender, error.to_string()).await;
                        return Err(());
                    }
                },
            };
            match open_contained(self.cache_dir(), hash, &path, None).await {
                Ok(Some(file)) => return Ok(file),
                Ok(None) => {
                    self.send_error(sender, "unsafe path").await;
                    return Err(());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    let _ = self.send_chunk(sender, Err(error)).await;
                    return Err(());
                }
            }
            if self.lock().entry(hash).is_none() {
                self.send_error(sender, "torrent stopped").await;
                return Err(());
            }
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = sender.closed() => return Err(()),
            }
            delay = (delay * 2).min(FILE_OPEN_BACKOFF);
        }
    }

    async fn mark_complete_if_backend_done(
        self: &Arc<Self>,
        hash: InfoHash,
        reference: &BackendRef,
        chosen: &ChosenFile,
    ) {
        let inner = self.clone();
        let reference = *reference;
        let chosen = chosen.clone();
        let _ = self
            .detached(async move { inner.mark_complete_locked(hash, &reference, &chosen).await })
            .await;
    }

    async fn mark_complete_locked(
        &self,
        hash: InfoHash,
        reference: &BackendRef,
        chosen: &ChosenFile,
    ) -> Result<(), ServiceError> {
        match self.backend.availability(reference, chosen).await {
            Ok(Availability::Complete) => {}
            Err(BackendError::NotFound) => {
                self.clear_ready(hash);
                return Ok(());
            }
            _ => return Ok(()),
        }
        let _mutation = self.mutation.lock().await;
        let already = {
            let state = self.lock();
            state
                .entry(hash)
                .and_then(|entry| entry.file(chosen.idx))
                .is_some_and(|file| file.progress == FileProgress::Complete)
        };
        if already {
            return Ok(());
        }
        let key = FileKey {
            hash,
            idx: chosen.idx,
        };
        if let Err(error) = self
            .update_file(key, |file| file.progress = FileProgress::Complete)
            .await
        {
            tracing::warn!(%error, "mark complete");
            return Ok(());
        }
        drop(_mutation);
        self.wake_prefetch();
        Ok(())
    }
}

pub(super) async fn open_cached_file(
    cache_dir: &Path,
    hash: InfoHash,
    file: &CachedFile,
) -> Option<tokio::fs::File> {
    let absolute = cache_dir.join(hash.to_string()).join(file.path.as_path());
    open_contained(cache_dir, hash, &absolute, Some(file.len.get()))
        .await
        .ok()
        .flatten()
}

async fn open_contained(
    cache_dir: &Path,
    hash: InfoHash,
    path: &Path,
    expected_len: Option<u64>,
) -> std::io::Result<Option<tokio::fs::File>> {
    let root = cache_dir.join(hash.to_string());
    let real_cache = tokio::fs::canonicalize(cache_dir).await?;
    let real_root = tokio::fs::canonicalize(&root).await?;
    if real_root.parent() != Some(real_cache.as_path()) {
        return Ok(None);
    }
    let real_file = tokio::fs::canonicalize(path).await?;
    if !real_file.starts_with(&real_root) || real_file == real_root {
        return Ok(None);
    }
    let fd = rustix::fs::open(
        &real_file,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|error| std::io::Error::from_raw_os_error(error.raw_os_error()))?;
    let std_file = std::fs::File::from(fd);
    let metadata = std_file.metadata()?;
    if !metadata.is_file() {
        return Ok(None);
    }
    if let Some(expected) = expected_len
        && metadata.len() != expected
    {
        return Ok(None);
    }
    Ok(Some(tokio::fs::File::from_std(std_file)))
}

pub enum PlayBody {
    Empty,
    Stream(PlayStream),
}

impl PlayBody {
    pub fn into_axum(self) -> axum::body::Body {
        match self {
            Self::Empty => axum::body::Body::empty(),
            Self::Stream(stream) => axum::body::Body::new(stream),
        }
    }
}

pub struct PlayStream {
    rx: mpsc::Receiver<Chunk>,
    expected: u64,
    delivered: u64,
    failed: bool,
}

impl PlayStream {
    fn new(rx: mpsc::Receiver<Chunk>, expected: u64) -> Self {
        Self {
            rx,
            expected,
            delivered: 0,
            failed: false,
        }
    }
}

impl HttpBody for PlayStream {
    type Data = axum::body::Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        match this.rx.poll_recv(cx) {
            Poll::Ready(Some(Ok(data))) => {
                this.delivered += data.len() as u64;
                Poll::Ready(Some(Ok(Frame::data(data))))
            }
            Poll::Ready(Some(Err(error))) => {
                this.failed = true;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) if !this.failed && this.delivered < this.expected => {
                this.failed = true;
                Poll::Ready(Some(Err(std::io::Error::other(
                    "stream ended before its declared length",
                ))))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}
