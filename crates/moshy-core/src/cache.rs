use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use yuvutils_rs::{yuv420_to_rgba, YuvPlanarImage, YuvRange, YuvStandardMatrix};

use crate::error::{MoshyError, Result};

/// Maximum YUV420p LRU cache size: 256 MiB.
pub const MAX_CACHE_BYTES: usize = 256 * 1024 * 1024;

/// Returns the expected byte length of a packed YUV420p frame for even dimensions.
pub fn expected_yuv420_len(width: u32, height: u32) -> Result<usize> {
    if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(MoshyError::InvalidDimensions { width, height });
    }
    let y_len = (width as usize) * (height as usize);
    Ok(y_len + y_len / 2)
}

/// Thread-safe reusable byte buffer pool to avoid per-frame allocations on the hot path.
#[derive(Debug)]
pub struct BufferPool {
    buffers: Mutex<Vec<Vec<u8>>>,
    max_buffers: usize,
}

impl BufferPool {
    pub fn new(max_buffers: usize) -> Self {
        Self {
            buffers: Mutex::new(Vec::with_capacity(max_buffers.min(64))),
            max_buffers,
        }
    }

    /// Acquires a buffer of exact length `len`, reusing a pooled allocation if available.
    pub fn acquire(&self, len: usize) -> Vec<u8> {
        let mut guard = self.buffers.lock().expect("BufferPool mutex poisoned");
        if let Some(mut buf) = guard.pop() {
            buf.resize(len, 0);
            buf
        } else {
            vec![0u8; len]
        }
    }

    /// Returns a buffer to the pool for future reuse.
    pub fn release(&self, mut buf: Vec<u8>) {
        let mut guard = self.buffers.lock().expect("BufferPool mutex poisoned");
        if guard.len() < self.max_buffers {
            buf.clear();
            guard.push(buf);
        }
    }

    pub fn pooled_count(&self) -> usize {
        self.buffers.lock().expect("BufferPool mutex poisoned").len()
    }
}

impl Default for BufferPool {
    fn default() -> Self {
        Self::new(64)
    }
}

/// Decoded YUV420p frame stored in the LRU cache.
#[derive(Debug, Clone)]
pub struct Yuv420Frame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Yuv420Frame {
    pub fn new(width: u32, height: u32, data: Vec<u8>) -> Result<Self> {
        let expected = expected_yuv420_len(width, height)?;
        if data.len() != expected {
            return Err(MoshyError::InvalidMedia(format!(
                "YUV420p buffer length mismatch: got {}, expected {} for {}x{}",
                data.len(),
                expected,
                width,
                height
            )));
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Converts this YUV420p frame to packed RGBA8888 using SIMD-accelerated `yuvutils-rs`.
    pub fn to_rgba(&self, rgba_out: &mut Vec<u8>) -> Result<()> {
        let w = self.width as usize;
        let h = self.height as usize;
        let y_len = w * h;
        let uv_len = y_len / 4;

        let y_plane = &self.data[..y_len];
        let u_plane = &self.data[y_len..y_len + uv_len];
        let v_plane = &self.data[y_len + uv_len..y_len + 2 * uv_len];

        let planar = YuvPlanarImage {
            y_plane,
            y_stride: self.width,
            u_plane,
            u_stride: self.width / 2,
            v_plane,
            v_stride: self.width / 2,
            width: self.width,
            height: self.height,
        };

        let rgba_len = w * h * 4;
        rgba_out.resize(rgba_len, 0);

        let matrix = if self.height >= 720 {
            YuvStandardMatrix::Bt709
        } else {
            YuvStandardMatrix::Bt601
        };

        yuv420_to_rgba(
            &planar,
            rgba_out,
            self.width * 4,
            YuvRange::Limited,
            matrix,
        )
        .map_err(|e| MoshyError::InvalidMedia(format!("YUV->RGBA conversion failed: {e:?}")))?;

        Ok(())
    }
}

/// Cache key: `(timeline_generation, frame_index)`.
pub type CacheKey = (u64, u64);

/// Byte-bounded LRU cache for decoded YUV420p frames, backed by `BufferPool`.
#[derive(Debug)]
pub struct YuvLruCache {
    max_bytes: usize,
    current_bytes: usize,
    entries: HashMap<CacheKey, Yuv420Frame>,
    order: VecDeque<CacheKey>,
    pool: Arc<BufferPool>,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

impl YuvLruCache {
    pub fn new(max_bytes: usize, pool: Arc<BufferPool>) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
            pool,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub fn default_256mb(pool: Arc<BufferPool>) -> Self {
        Self::new(MAX_CACHE_BYTES, pool)
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        while self.current_bytes > self.max_bytes {
            let Some(evict_key) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&evict_key) {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.data.len());
                self.pool.release(evicted.data);
                self.evictions += 1;
            }
        }
    }

    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up a frame and promotes it to most-recently-used on hit.
    pub fn get(&mut self, key: CacheKey) -> Option<&Yuv420Frame> {
        if self.entries.contains_key(&key) {
            self.hits += 1;
            self.touch(key);
            self.entries.get(&key)
        } else {
            self.misses += 1;
            None
        }
    }

    /// Inserts a frame, evicting least-recently-used frames if needed to stay within `max_bytes`.
    pub fn insert(&mut self, key: CacheKey, frame: Yuv420Frame) {
        let frame_bytes = frame.data.len();
        if frame_bytes > self.max_bytes {
            self.pool.release(frame.data);
            return;
        }

        if let Some(old) = self.entries.remove(&key) {
            self.current_bytes = self.current_bytes.saturating_sub(old.data.len());
            self.order.retain(|&k| k != key);
            self.pool.release(old.data);
        }

        while self.current_bytes + frame_bytes > self.max_bytes {
            let Some(evict_key) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&evict_key) {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.data.len());
                self.pool.release(evicted.data);
                self.evictions += 1;
            }
        }

        self.current_bytes += frame_bytes;
        self.entries.insert(key, frame);
        self.order.push_back(key);
    }

    pub fn clear(&mut self) {
        for (_, frame) in self.entries.drain() {
            self.pool.release(frame.data);
        }
        self.order.clear();
        self.current_bytes = 0;
    }

    fn touch(&mut self, key: CacheKey) {
        if self.order.back().copied() == Some(key) {
            return;
        }
        self.order.retain(|&k| k != key);
        self.order.push_back(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_cache_evicts_oldest_and_recycles_to_pool() {
        let pool = Arc::new(BufferPool::new(8));
        // 4x4 YUV420p = 16 + 4 + 4 = 24 bytes per frame.
        // Max 48 bytes -> holds at most 2 frames.
        let mut cache = YuvLruCache::new(48, Arc::clone(&pool));

        let f0 = Yuv420Frame::new(4, 4, pool.acquire(24)).unwrap();
        let f1 = Yuv420Frame::new(4, 4, pool.acquire(24)).unwrap();
        let f2 = Yuv420Frame::new(4, 4, pool.acquire(24)).unwrap();

        cache.insert((1, 0), f0);
        cache.insert((1, 1), f1);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.current_bytes(), 48);

        // Touch (1, 0) so (1, 1) becomes LRU.
        assert!(cache.get((1, 0)).is_some());
        assert_eq!(cache.hits, 1);

        // Insert (1, 2) -> (1, 1) must be evicted and returned to pool.
        cache.insert((1, 2), f2);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.evictions, 1);
        assert!(cache.get((1, 1)).is_none());
        assert!(cache.get((1, 0)).is_some());
        assert!(cache.get((1, 2)).is_some());
        assert_eq!(pool.pooled_count(), 1);
    }

    #[test]
    fn simd_yuv420_to_rgba_converts_valid_frame() {
        // 4x4 gray frame in YUV420p limited range (Y=128, U=128, V=128)
        let mut data = vec![128u8; 16]; // Y
        data.extend_from_slice(&[128u8; 4]); // U
        data.extend_from_slice(&[128u8; 4]); // V

        let frame = Yuv420Frame::new(4, 4, data).unwrap();
        let mut rgba = Vec::new();
        frame.to_rgba(&mut rgba).unwrap();

        assert_eq!(rgba.len(), 4 * 4 * 4);
        // Alpha channel should be 255
        assert_eq!(rgba[3], 255);
        // R, G, B should be roughly neutral gray (~128)
        assert!((rgba[0] as i16 - rgba[1] as i16).abs() <= 2);
        assert!((rgba[1] as i16 - rgba[2] as i16).abs() <= 2);
    }
}
