use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

use flate2::read::{DeflateDecoder, ZlibDecoder};
use thiserror::Error;
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptDecrypt, BCryptDestroyKey, BCryptGenerateSymmetricKey,
    BCryptOpenAlgorithmProvider, BCryptSetProperty, BCRYPT_AES_ALGORITHM, BCRYPT_ALG_HANDLE,
    BCRYPT_CHAINING_MODE, BCRYPT_FLAGS, BCRYPT_HANDLE, BCRYPT_KEY_HANDLE,
    BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

/// Maximum uncompressed BHD5 size accepted from ME3 `.bhd.zz` cache (64 MiB guard).
const MAX_BHD5_UNCOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum uncompressed DCX payload size accepted (512 MiB guard).
const MAX_DCX_UNCOMPRESSED_BYTES: usize = 512 * 1024 * 1024;
/// Standard Nightreign / Elden Ring BHD5 entry stride (bytes).
const BHD5_ENTRY_STRIDE: usize = 40;

#[derive(Debug, Error)]
pub enum AssetError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ME3 cache directory not found: {0}")]
    CacheNotFound(PathBuf),
    #[error("no valid data0 BHD5 cache entry found in {0}")]
    NoMatchingBhd5(PathBuf),
    #[error("invalid binary format: {0}")]
    InvalidFormat(String),
    #[error("archive entry not found: {0}")]
    EntryNotFound(String),
    #[error("Windows CNG AES decryption failed: {0}")]
    Crypto(String),
    #[error("Oodle library unavailable: {0}")]
    OodleUnavailable(String),
    #[error("Oodle decompression failed: {0}")]
    OodleDecompressFailed(String),
    #[error("SBLYT XML parse error: {0}")]
    XmlParse(String),
    #[error("PNG decode error: {0}")]
    ImageDecode(String),
}

/// Mip-0 raw pixel/block slice extracted from a DDS texture (ready for direct GPU BC7/RGBA upload).
#[derive(Debug, Clone)]
pub struct DdsSlice {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub dxgi_format: u32,
    pub mip_count: u32,
    pub row_pitch: u32,
    pub data: Vec<u8>,
}

/// Computes the FromSoft 64-bit BHD5 path hash (prime `0x85`).
///
/// Normalizes `\` to `/`, ensures a leading `/`, and lowercases ASCII characters.
pub fn bhd_hash64(virtual_path: &str) -> u64 {
    let mut h: u64 = 0;
    let bytes = virtual_path.as_bytes();
    let needs_leading_slash = match bytes.first() {
        Some(b'/' | b'\\') => false,
        _ => true,
    };
    if needs_leading_slash {
        h = h.wrapping_mul(0x85).wrapping_add(b'/' as u64);
    }
    for &b in bytes {
        let norm = if b == b'\\' {
            b'/'
        } else {
            b.to_ascii_lowercase()
        };
        h = h.wrapping_mul(0x85).wrapping_add(norm as u64);
    }
    h
}

#[derive(Debug, Clone, Copy)]
struct Bhd5Entry {
    padded_size: u32,
    unpadded_size: u32,
    file_offset: u64,
    aes_key_offset: u64,
}

/// Read-only reader for retail `data0.bdt` indexed by ME3's decrypted `.bhd.zz` cache.
pub struct RetailArchiveReader {
    game_dir: PathBuf,
    bdt_path: PathBuf,
    bhd_bytes: Vec<u8>,
    entries: HashMap<u64, Bhd5Entry>,
}

impl RetailArchiveReader {
    /// Opens `data0.bdt` by locating the newest matching decrypted `data0` BHD5 inside `me3_cache_dir`.
    ///
    /// Never panics on missing, empty, corrupt, or stale multi-version `.bhd.zz` files.
    pub fn open_from_me3_cache(game_dir: &Path, me3_cache_dir: &Path) -> Result<Self, AssetError> {
        if !me3_cache_dir.is_dir() {
            return Err(AssetError::CacheNotFound(me3_cache_dir.to_path_buf()));
        }

        let bdt_path = game_dir.join("data0.bdt");
        let bdt_meta = fs::metadata(&bdt_path)?;
        let bdt_len = bdt_meta.len();
        if bdt_len == 0 {
            return Err(AssetError::InvalidFormat(format!(
                "empty data0.bdt at {}",
                bdt_path.display()
            )));
        }

        // Collect `*.bhd.zz` files sorted newest-first by modification time.
        let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
        for entry in fs::read_dir(me3_cache_dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !name.to_ascii_lowercase().ends_with(".bhd.zz") {
                continue;
            }
            let mtime = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            candidates.push((mtime, path));
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let probe_sblyt = bhd_hash64("/menu/01_common_h.sblytbnd.dcx");
        let probe_tpf = bhd_hash64("/menu/01_common_h.tpf.dcx");
        let probe_font = bhd_hash64("/font/EU_Std/font.gfx");

        let mut fallback_match: Option<RetailArchiveReader> = None;

        for (_, zz_path) in candidates {
            let Ok(bhd_bytes) = decompress_me3_bhd_zz(&zz_path) else {
                continue;
            };
            let Ok(entries) = parse_bhd5_entries(&bhd_bytes) else {
                continue;
            };

            // Must look like `data0` (contains at least one of our UI / font targets).
            let has_ui_or_font = entries.contains_key(&probe_sblyt)
                || entries.contains_key(&probe_tpf)
                || entries.contains_key(&probe_font);
            if !has_ui_or_font {
                continue;
            }

            // Ensure matched target entries lie within `data0.bdt`.
            let probe_bounds_ok = [probe_sblyt, probe_tpf, probe_font].iter().all(|h| {
                entries.get(h).map_or(true, |e| {
                    e.file_offset
                        .checked_add(e.padded_size as u64)
                        .is_some_and(|end| end <= bdt_len)
                })
            });
            if !probe_bounds_ok {
                continue;
            }

            let reader = RetailArchiveReader {
                game_dir: game_dir.to_path_buf(),
                bdt_path: bdt_path.clone(),
                bhd_bytes,
                entries,
            };

            // Live magic verification against `data0.bdt` prevents selecting a stale cache
            // from an older game patch when multiple `data0` `.bhd.zz` files coexist.
            if reader.verify_probe_magic_in_bdt(probe_sblyt, b"DCX\0")
                || reader.verify_probe_magic_in_bdt(probe_font, b"GFX")
            {
                log::info!(
                    "Matched live data0 BHD5 cache: {} ({} entries)",
                    zz_path.display(),
                    reader.entries.len()
                );
                return Ok(reader);
            }

            if fallback_match.is_none() {
                fallback_match = Some(reader);
            }
        }

        if let Some(reader) = fallback_match {
            log::warn!(
                "Using newest data0 BHD5 candidate without probe magic match ({} entries)",
                reader.entries.len()
            );
            return Ok(reader);
        }

        Err(AssetError::NoMatchingBhd5(me3_cache_dir.to_path_buf()))
    }

    /// Returns true if the indexed BHD5 contains an entry for `virtual_path`.
    pub fn contains(&self, virtual_path: &str) -> bool {
        self.entries.contains_key(&bhd_hash64(virtual_path))
    }

    /// Reads, AES-128-ECB decrypts, and (if DCX-wrapped) decompresses a virtual archive file.
    pub fn read_file(&self, virtual_path: &str) -> Result<Vec<u8>, AssetError> {
        let hash = bhd_hash64(virtual_path);
        let entry = *self
            .entries
            .get(&hash)
            .ok_or_else(|| AssetError::EntryNotFound(virtual_path.to_string()))?;

        let mut data = self.read_raw_decrypted(entry)?;
        if data.starts_with(b"DCX\0") {
            data = decompress_dcx(&data, &self.game_dir)?;
        }
        Ok(data)
    }

    fn verify_probe_magic_in_bdt(&self, probe_hash: u64, expected_prefix: &[u8]) -> bool {
        let Some(&entry) = self.entries.get(&probe_hash) else {
            return false;
        };
        if entry.padded_size < 16 {
            return false;
        }
        let Ok(mut file) = File::open(&self.bdt_path) else {
            return false;
        };
        if file.seek(SeekFrom::Start(entry.file_offset)).is_err() {
            return false;
        }
        let mut head = [0u8; 16];
        if file.read_exact(&mut head).is_err() {
            return false;
        }
        if entry.aes_key_offset != 0 {
            let Ok((key, ranges)) = parse_aes_key_and_ranges(&self.bhd_bytes, entry.aes_key_offset)
            else {
                return false;
            };
            let first_block_encrypted = ranges.iter().any(|&(s, e)| s == 0 && e >= 16);
            if first_block_encrypted {
                let Ok(dec) = decrypt_aes128_ecb(&key, &head) else {
                    return false;
                };
                return dec.starts_with(expected_prefix);
            }
        }
        head.starts_with(expected_prefix)
    }

    fn read_raw_decrypted(&self, entry: Bhd5Entry) -> Result<Vec<u8>, AssetError> {
        let padded_len = entry.padded_size as usize;
        let mut file = File::open(&self.bdt_path)?;
        let file_len = file.metadata()?.len();
        let end_off = entry
            .file_offset
            .checked_add(padded_len as u64)
            .ok_or_else(|| AssetError::InvalidFormat("BHD5 entry offset overflow".into()))?;
        if end_off > file_len {
            return Err(AssetError::InvalidFormat(format!(
                "BHD5 slice [{}..{}] exceeds data0.bdt length {}",
                entry.file_offset, end_off, file_len
            )));
        }

        file.seek(SeekFrom::Start(entry.file_offset))?;
        let mut data = vec![0u8; padded_len];
        file.read_exact(&mut data)?;

        if entry.aes_key_offset != 0 {
            let (key, ranges) = parse_aes_key_and_ranges(&self.bhd_bytes, entry.aes_key_offset)?;
            let mut cipher = CngAesEcbKey::new(&key)?;
            for (start, end) in ranges {
                if start < 0 || end <= start {
                    continue;
                }
                let Ok(start_usize) = usize::try_from(start) else {
                    continue;
                };
                let Ok(end_usize_raw) = usize::try_from(end) else {
                    continue;
                };
                if start_usize >= data.len() {
                    continue;
                }
                let end_usize = end_usize_raw.min(data.len());
                let block_len = ((end_usize - start_usize) / 16) * 16;
                if block_len == 0 {
                    continue;
                }
                let dec = cipher.decrypt(&data[start_usize..start_usize + block_len])?;
                data[start_usize..start_usize + block_len].copy_from_slice(&dec);
            }
        }

        if entry.unpadded_size > 0 && (entry.unpadded_size as usize) <= data.len() {
            data.truncate(entry.unpadded_size as usize);
        }
        Ok(data)
    }
}

fn decompress_me3_bhd_zz(path: &Path) -> Result<Vec<u8>, AssetError> {
    let raw = fs::read(path)?;
    if raw.len() < 5 {
        return Err(AssetError::InvalidFormat(
            ".bhd.zz file shorter than 5 bytes".into(),
        ));
    }
    let expected_len = u32::from_le_bytes(raw[0..4].try_into().unwrap()) as u64;
    if expected_len == 0 || expected_len > MAX_BHD5_UNCOMPRESSED_BYTES {
        return Err(AssetError::InvalidFormat(format!(
            "unreasonable .bhd.zz uncompressed length: {}",
            expected_len
        )));
    }

    let decoder = DeflateDecoder::new(&raw[4..]);
    let mut limited = decoder.take(MAX_BHD5_UNCOMPRESSED_BYTES + 1);
    let mut out = Vec::with_capacity((expected_len as usize).min(4 * 1024 * 1024));
    limited.read_to_end(&mut out)?;
    if (out.len() as u64) > MAX_BHD5_UNCOMPRESSED_BYTES {
        return Err(AssetError::InvalidFormat(
            ".bhd.zz exceeded uncompressed safety cap".into(),
        ));
    }
    Ok(out)
}

fn parse_bhd5_entries(bhd: &[u8]) -> Result<HashMap<u64, Bhd5Entry>, AssetError> {
    if bhd.len() < 28 || &bhd[0..4] != b"BHD5" {
        return Err(AssetError::InvalidFormat("missing BHD5 magic".into()));
    }

    let bucket_count = read_u32_le(bhd, 16)? as usize;
    let bucket_offset = read_u32_le(bhd, 20)? as usize;
    let salt_len = read_u32_le(bhd, 24)? as usize;

    let salt_end = 28usize
        .checked_add(salt_len)
        .ok_or_else(|| AssetError::InvalidFormat("BHD5 salt length overflow".into()))?;
    if salt_end > bhd.len() {
        return Err(AssetError::InvalidFormat(
            "BHD5 salt extends past EOF".into(),
        ));
    }

    let bucket_table_bytes = bucket_count
        .checked_mul(8)
        .ok_or_else(|| AssetError::InvalidFormat("BHD5 bucket table overflow".into()))?;
    let bucket_table_end = bucket_offset
        .checked_add(bucket_table_bytes)
        .ok_or_else(|| AssetError::InvalidFormat("BHD5 bucket offset overflow".into()))?;
    if bucket_table_end > bhd.len() {
        return Err(AssetError::InvalidFormat(
            "BHD5 bucket table extends past EOF".into(),
        ));
    }

    let mut entries = HashMap::with_capacity(bucket_count.saturating_mul(8));
    for bi in 0..bucket_count {
        let boff = bucket_offset + bi * 8;
        let entry_count = read_u32_le(bhd, boff)? as usize;
        let entries_offset = read_u32_le(bhd, boff + 4)? as usize;
        if entry_count == 0 {
            continue;
        }
        let span = entry_count
            .checked_mul(BHD5_ENTRY_STRIDE)
            .ok_or_else(|| AssetError::InvalidFormat("BHD5 entry span overflow".into()))?;
        let end = entries_offset
            .checked_add(span)
            .ok_or_else(|| AssetError::InvalidFormat("BHD5 entry end overflow".into()))?;
        if end > bhd.len() {
            return Err(AssetError::InvalidFormat(
                "BHD5 bucket entries extend past EOF".into(),
            ));
        }

        for ei in 0..entry_count {
            let eoff = entries_offset + ei * BHD5_ENTRY_STRIDE;
            let file_hash = read_u64_le(bhd, eoff)?;
            let padded_size = read_u32_le(bhd, eoff + 8)?;
            let unpadded_size = read_u32_le(bhd, eoff + 12)?;
            let file_offset = read_u64_le(bhd, eoff + 16)?;
            // eoff + 24..32 is salted SHA-256 offset; eoff + 32..40 is AES key offset.
            let aes_key_offset = read_u64_le(bhd, eoff + 32)?;
            entries.insert(
                file_hash,
                Bhd5Entry {
                    padded_size,
                    unpadded_size,
                    file_offset,
                    aes_key_offset,
                },
            );
        }
    }

    Ok(entries)
}

fn parse_aes_key_and_ranges(
    bhd: &[u8],
    aes_key_offset: u64,
) -> Result<([u8; 16], Vec<(i64, i64)>), AssetError> {
    let off = usize::try_from(aes_key_offset)
        .map_err(|_| AssetError::InvalidFormat("AES key offset overflow".into()))?;
    let hdr_end = off
        .checked_add(20)
        .ok_or_else(|| AssetError::InvalidFormat("AES key header overflow".into()))?;
    if hdr_end > bhd.len() {
        return Err(AssetError::InvalidFormat(
            "AES key header extends past BHD5 EOF".into(),
        ));
    }

    let mut key = [0u8; 16];
    key.copy_from_slice(&bhd[off..off + 16]);
    let range_count = read_u32_le(bhd, off + 16)? as usize;

    let ranges_bytes = range_count
        .checked_mul(16)
        .ok_or_else(|| AssetError::InvalidFormat("AES range count overflow".into()))?;
    let ranges_end = hdr_end
        .checked_add(ranges_bytes)
        .ok_or_else(|| AssetError::InvalidFormat("AES ranges end overflow".into()))?;
    if ranges_end > bhd.len() {
        return Err(AssetError::InvalidFormat(
            "AES ranges extend past BHD5 EOF".into(),
        ));
    }

    let mut ranges = Vec::with_capacity(range_count);
    for i in 0..range_count {
        let roff = hdr_end + i * 16;
        let start = read_i64_le(bhd, roff)?;
        let end = read_i64_le(bhd, roff + 8)?;
        ranges.push((start, end));
    }
    Ok((key, ranges))
}

/// RAII wrapper around Windows CNG `bcrypt.dll` AES-128-ECB symmetric key handle.
struct CngAesEcbKey {
    alg: BCRYPT_ALG_HANDLE,
    key: BCRYPT_KEY_HANDLE,
}

impl CngAesEcbKey {
    fn new(key_bytes: &[u8; 16]) -> Result<Self, AssetError> {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        let st = unsafe {
            BCryptOpenAlgorithmProvider(
                &mut alg,
                BCRYPT_AES_ALGORITHM,
                PCWSTR::null(),
                BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
            )
        };
        if st.is_err() {
            return Err(AssetError::Crypto(format!(
                "BCryptOpenAlgorithmProvider(AES) failed: 0x{:08X}",
                st.0 as u32
            )));
        }

        // UTF-16LE null-terminated "ChainingModeECB\0".
        let ecb_mode_utf16: Vec<u8> = "ChainingModeECB\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let st = unsafe {
            BCryptSetProperty(BCRYPT_HANDLE(alg.0), BCRYPT_CHAINING_MODE, &ecb_mode_utf16, 0)
        };
        if st.is_err() {
            unsafe {
                let _ = BCryptCloseAlgorithmProvider(alg, 0);
            }
            return Err(AssetError::Crypto(format!(
                "BCryptSetProperty(ChainingModeECB) failed: 0x{:08X}",
                st.0 as u32
            )));
        }

        let mut key = BCRYPT_KEY_HANDLE::default();
        let st = unsafe { BCryptGenerateSymmetricKey(alg, &mut key, None, key_bytes, 0) };
        if st.is_err() {
            unsafe {
                let _ = BCryptCloseAlgorithmProvider(alg, 0);
            }
            return Err(AssetError::Crypto(format!(
                "BCryptGenerateSymmetricKey failed: 0x{:08X}",
                st.0 as u32
            )));
        }

        Ok(Self { alg, key })
    }

    fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, AssetError> {
        if ciphertext.is_empty() {
            return Ok(Vec::new());
        }
        if ciphertext.len() % 16 != 0 {
            return Err(AssetError::Crypto(format!(
                "AES-128-ECB input length {} is not a multiple of 16",
                ciphertext.len()
            )));
        }
        let mut out = vec![0u8; ciphertext.len()];
        let mut out_len: u32 = 0;
        let st = unsafe {
            BCryptDecrypt(
                self.key,
                Some(ciphertext),
                None,
                None,
                Some(&mut out),
                &mut out_len,
                BCRYPT_FLAGS(0),
            )
        };
        if st.is_err() {
            return Err(AssetError::Crypto(format!(
                "BCryptDecrypt failed: 0x{:08X}",
                st.0 as u32
            )));
        }
        out.truncate(out_len as usize);
        Ok(out)
    }
}

impl Drop for CngAesEcbKey {
    fn drop(&mut self) {
        unsafe {
            let _ = BCryptDestroyKey(self.key);
            let _ = BCryptCloseAlgorithmProvider(self.alg, 0);
        }
    }
}

/// Decrypts raw AES-128-ECB blocks via Windows CNG (`bcrypt.dll`).
pub fn decrypt_aes128_ecb(key: &[u8; 16], ciphertext: &[u8]) -> Result<Vec<u8>, AssetError> {
    let mut handle = CngAesEcbKey::new(key)?;
    handle.decrypt(ciphertext)
}

type OodleLzDecompressFn = unsafe extern "C" fn(
    comp_buf: *const u8,
    comp_buf_size: isize,
    raw_buf: *mut u8,
    raw_len: isize,
    fuzz_safe: i32,
    check_crc: i32,
    verbosity: i32,
    dec_buf_base: *mut u8,
    dec_buf_size: isize,
    fp_callback: *const c_void,
    callback_user_data: *mut c_void,
    decoder_memory: *mut u8,
    decoder_memory_size: isize,
    thread_phase: i32,
) -> isize;

static OODLE_DECOMPRESS: OnceLock<OodleLzDecompressFn> = OnceLock::new();

fn resolve_oodle_decompress(game_dir: &Path) -> Result<OodleLzDecompressFn, AssetError> {
    if let Some(&func) = OODLE_DECOMPRESS.get() {
        return Ok(func);
    }

    let hmod: HMODULE = unsafe {
        match GetModuleHandleW(w!("oo2core_9_win64.dll")) {
            Ok(m) if !m.is_invalid() => m,
            _ => {
                let dll_path = game_dir.join("oo2core_9_win64.dll");
                let wide: Vec<u16> = dll_path
                    .as_os_str()
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                LoadLibraryW(PCWSTR(wide.as_ptr())).map_err(|err| {
                    AssetError::OodleUnavailable(format!(
                        "failed to load {}: {}",
                        dll_path.display(),
                        err
                    ))
                })?
            }
        }
    };

    let proc = unsafe { GetProcAddress(hmod, s!("OodleLZ_Decompress")) }.ok_or_else(|| {
        AssetError::OodleUnavailable("OodleLZ_Decompress export not found".into())
    })?;
    let func: OodleLzDecompressFn = unsafe { std::mem::transmute(proc) };
    let _ = OODLE_DECOMPRESS.set(func);
    Ok(func)
}

fn find_fourcc(haystack: &[u8], tag: &[u8; 4], max_scan: usize) -> Option<usize> {
    let limit = haystack.len().min(max_scan);
    if limit < 4 {
        return None;
    }
    haystack[..limit].windows(4).position(|w| w == tag)
}

/// Decompresses a FromSoft `DCX\0` container (`KRAK` via Oodle, `DFLT`/`EDGE` via zlib/deflate).
pub fn decompress_dcx(buf: &[u8], game_dir: &Path) -> Result<Vec<u8>, AssetError> {
    if buf.len() < 48 || &buf[0..4] != b"DCX\0" {
        return Err(AssetError::InvalidFormat("invalid DCX header".into()));
    }

    let dcs_off = find_fourcc(buf, b"DCS\0", 256)
        .ok_or_else(|| AssetError::InvalidFormat("DCX missing DCS section".into()))?;
    let dcp_off = find_fourcc(buf, b"DCP\0", 256)
        .ok_or_else(|| AssetError::InvalidFormat("DCX missing DCP section".into()))?;
    let dca_off = find_fourcc(buf, b"DCA\0", 256)
        .ok_or_else(|| AssetError::InvalidFormat("DCX missing DCA section".into()))?;

    let uncomp_size = read_u32_be(buf, dcs_off + 4)? as usize;
    let comp_size = read_u32_be(buf, dcs_off + 8)? as usize;
    if uncomp_size == 0 || uncomp_size > MAX_DCX_UNCOMPRESSED_BYTES {
        return Err(AssetError::InvalidFormat(format!(
            "unreasonable DCX uncompressed size: {}",
            uncomp_size
        )));
    }

    if dcp_off + 8 > buf.len() {
        return Err(AssetError::InvalidFormat("truncated DCX DCP header".into()));
    }
    let comp_type = &buf[dcp_off + 4..dcp_off + 8];
    let dca_size = read_u32_be(buf, dca_off + 4)? as usize;
    let data_off = dca_off
        .checked_add(dca_size)
        .ok_or_else(|| AssetError::InvalidFormat("DCX DCA offset overflow".into()))?;
    let data_end = data_off
        .checked_add(comp_size)
        .ok_or_else(|| AssetError::InvalidFormat("DCX data end overflow".into()))?;
    if data_end > buf.len() {
        return Err(AssetError::InvalidFormat(format!(
            "DCX compressed payload [{}..{}] exceeds buffer length {}",
            data_off,
            data_end,
            buf.len()
        )));
    }
    let comp_slice = &buf[data_off..data_end];

    match comp_type {
        b"KRAK" => {
            let decompress = resolve_oodle_decompress(game_dir)?;
            let mut out = vec![0u8; uncomp_size];
            let written = unsafe {
                decompress(
                    comp_slice.as_ptr(),
                    comp_slice.len() as isize,
                    out.as_mut_ptr(),
                    uncomp_size as isize,
                    1, // OodleLZ_FuzzSafe_Yes
                    0, // OodleLZ_CheckCRC_No
                    0, // OodleLZ_Verbosity_None
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                    3, // OodleLZ_Decode_Unthreaded
                )
            };
            if written != uncomp_size as isize {
                return Err(AssetError::OodleDecompressFailed(format!(
                    "OodleLZ_Decompress returned {} (expected {})",
                    written, uncomp_size
                )));
            }
            Ok(out)
        }
        b"DFLT" => {
            let mut decoder = ZlibDecoder::new(comp_slice);
            let mut out = Vec::with_capacity(uncomp_size);
            decoder.read_to_end(&mut out)?;
            Ok(out)
        }
        other => Err(AssetError::InvalidFormat(format!(
            "unsupported DCX compression type: {:?}",
            String::from_utf8_lossy(other)
        ))),
    }
}

/// Parses a FromSoft `BND4` archive (such as unpacked `01_common_h.sblytbnd.dcx`) into `(name, data)` entries.
pub fn parse_bnd4_entries(bnd4_bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, AssetError> {
    if bnd4_bytes.len() < 64 || &bnd4_bytes[0..4] != b"BND4" {
        return Err(AssetError::InvalidFormat("missing BND4 magic".into()));
    }

    let bit_big_endian = bnd4_bytes[10] != 0;
    let file_count = read_u32_le(bnd4_bytes, 12)? as usize;
    let header_size = read_u64_le(bnd4_bytes, 16)? as usize;
    let entry_header_size = read_u64_le(bnd4_bytes, 32)? as usize;
    let unicode = bnd4_bytes[48] != 0;
    let raw_fmt = bnd4_bytes[49];

    // SoulsFormats Binder.Format bit ordering: when `bit_big_endian == true` (standard for modern
    // FromSoft BND4 archives like Nightreign's `01_common_h.sblytbnd`), format bits are stored
    // MSB-first (e.g. `0x74` -> `0x2E`: IDs | Names1 | Names2 | Compression), so reverse bits.
    let fmt = if bit_big_endian {
        raw_fmt.reverse_bits()
    } else {
        raw_fmt
    };
    let has_ids = (fmt & 0x02) != 0;
    let has_names = (fmt & 0x0C) != 0;
    let has_long_offsets = (fmt & 0x10) != 0;
    let has_compression = (fmt & 0x20) != 0;

    let table_bytes = file_count
        .checked_mul(entry_header_size)
        .ok_or_else(|| AssetError::InvalidFormat("BND4 entry table overflow".into()))?;
    let table_end = header_size
        .checked_add(table_bytes)
        .ok_or_else(|| AssetError::InvalidFormat("BND4 header end overflow".into()))?;
    if entry_header_size < 16 || table_end > bnd4_bytes.len() {
        return Err(AssetError::InvalidFormat(
            "BND4 entry table extends past EOF".into(),
        ));
    }

    let mut out = Vec::with_capacity(file_count);
    for i in 0..file_count {
        let eoff = header_size + i * entry_header_size;
        let mut cursor = eoff;

        // 4-byte flags + 4-byte padding (8 bytes total).
        let _flags = read_u32_le(bnd4_bytes, cursor)?;
        cursor += 8;

        let compressed_size = read_u64_le(bnd4_bytes, cursor)? as usize;
        cursor += 8;

        let _uncompressed_size = if has_compression {
            let v = read_u64_le(bnd4_bytes, cursor)?;
            cursor += 8;
            v
        } else {
            compressed_size as u64
        };

        let data_offset = if has_long_offsets {
            let v = read_u64_le(bnd4_bytes, cursor)? as usize;
            cursor += 8;
            v
        } else {
            let v = read_u32_le(bnd4_bytes, cursor)? as usize;
            cursor += 4;
            v
        };

        let entry_id = if has_ids {
            let v = read_u32_le(bnd4_bytes, cursor)?;
            cursor += 4;
            v
        } else {
            i as u32
        };

        let name = if has_names && cursor + 4 <= eoff + entry_header_size {
            let name_offset = read_u32_le(bnd4_bytes, cursor)? as usize;
            read_c_string(bnd4_bytes, name_offset, unicode)?
        } else {
            format!("entry_{}", entry_id)
        };

        let data_end = data_offset
            .checked_add(compressed_size)
            .ok_or_else(|| AssetError::InvalidFormat("BND4 data end overflow".into()))?;
        if data_end > bnd4_bytes.len() {
            return Err(AssetError::InvalidFormat(format!(
                "BND4 entry '{}' data [{}..{}] exceeds EOF {}",
                name,
                data_offset,
                data_end,
                bnd4_bytes.len()
            )));
        }

        out.push((name, bnd4_bytes[data_offset..data_end].to_vec()));
    }

    Ok(out)
}

/// Extracts ONLY the requested texture names from a FromSoft `TPF\0` archive as mip-0 `DdsSlice`s.
pub fn extract_tpf_dds(
    tpf_bytes: &[u8],
    wanted_names: &[&str],
) -> Result<HashMap<String, DdsSlice>, AssetError> {
    if tpf_bytes.len() < 16 || &tpf_bytes[0..4] != b"TPF\0" {
        return Err(AssetError::InvalidFormat("missing TPF magic".into()));
    }

    let tex_count = read_u32_le(tpf_bytes, 8)? as usize;
    let platform = tpf_bytes[12];
    let encoding = tpf_bytes[14];
    if platform != 0 {
        return Err(AssetError::InvalidFormat(format!(
            "unsupported TPF platform byte {} (expected 0 = PC)",
            platform
        )));
    }
    let unicode = encoding == 1;

    let mut result = HashMap::with_capacity(wanted_names.len());
    let mut pos: usize = 16;

    for _ in 0..tex_count {
        if pos + 20 > tpf_bytes.len() {
            return Err(AssetError::InvalidFormat(
                "TPF entry table truncated".into(),
            ));
        }

        let file_offset = read_u32_le(tpf_bytes, pos)? as usize;
        let file_size = read_u32_le(tpf_bytes, pos + 4)? as usize;
        let name_offset = read_u32_le(tpf_bytes, pos + 12)? as usize;
        let has_float_struct = read_u32_le(tpf_bytes, pos + 16)?;
        pos += 20;

        if has_float_struct == 1 {
            if pos + 8 > tpf_bytes.len() {
                return Err(AssetError::InvalidFormat(
                    "TPF float struct header truncated".into(),
                ));
            }
            let float_len = read_u32_le(tpf_bytes, pos + 4)? as usize;
            pos = pos
                .checked_add(8)
                .and_then(|v| v.checked_add(float_len))
                .ok_or_else(|| AssetError::InvalidFormat("TPF float struct overflow".into()))?;
            if pos > tpf_bytes.len() {
                return Err(AssetError::InvalidFormat(
                    "TPF float struct exceeds EOF".into(),
                ));
            }
        }

        let raw_name = read_c_string(tpf_bytes, name_offset, unicode)?;
        let stem = strip_dds_suffix(&raw_name);
        let matched_wanted = wanted_names
            .iter()
            .copied()
            .find(|w| strip_dds_suffix(w).eq_ignore_ascii_case(stem));

        if let Some(wanted_key) = matched_wanted {
            let end = file_offset
                .checked_add(file_size)
                .ok_or_else(|| AssetError::InvalidFormat("TPF texture offset overflow".into()))?;
            if end > tpf_bytes.len() {
                return Err(AssetError::InvalidFormat(format!(
                    "TPF texture '{}' [{}..{}] exceeds EOF {}",
                    raw_name,
                    file_offset,
                    end,
                    tpf_bytes.len()
                )));
            }
            let dds_slice = parse_dds_mip0(wanted_key, &tpf_bytes[file_offset..end])?;
            result.insert(wanted_key.to_string(), dds_slice);
            if result.len() == wanted_names.len() {
                break;
            }
        }
    }

    Ok(result)
}

fn strip_dds_suffix(name: &str) -> &str {
    name.strip_suffix(".dds")
        .or_else(|| name.strip_suffix(".DDS"))
        .unwrap_or(name)
}

/// Parses a standard DDS or DX10-extended DDS buffer and extracts ONLY mip-0 raw pixel/block bytes.
pub fn parse_dds_mip0(name: &str, dds_bytes: &[u8]) -> Result<DdsSlice, AssetError> {
    if dds_bytes.len() < 128 || &dds_bytes[0..4] != b"DDS " {
        return Err(AssetError::InvalidFormat(format!(
            "invalid DDS magic or truncated header for '{}'",
            name
        )));
    }
    let header_size = read_u32_le(dds_bytes, 4)?;
    if header_size != 124 {
        return Err(AssetError::InvalidFormat(format!(
            "unexpected DDS_HEADER dwSize {} for '{}'",
            header_size, name
        )));
    }

    let height = read_u32_le(dds_bytes, 12)?;
    let width = read_u32_le(dds_bytes, 16)?;
    let header_pitch = read_u32_le(dds_bytes, 20)?;
    let mip_count = read_u32_le(dds_bytes, 28)?.max(1);
    let pf_flags = read_u32_le(dds_bytes, 80)?;
    let fourcc = &dds_bytes[84..88];
    let rgb_bit_count = read_u32_le(dds_bytes, 88)?;
    let r_mask = read_u32_le(dds_bytes, 92)?;

    if width == 0 || height == 0 {
        return Err(AssetError::InvalidFormat(format!(
            "zero-dimension DDS {}x{} for '{}'",
            width, height, name
        )));
    }

    const DDPF_FOURCC: u32 = 0x4;
    let (dxgi_format, data_start) = if (pf_flags & DDPF_FOURCC) != 0 && fourcc == b"DX10" {
        if dds_bytes.len() < 148 {
            return Err(AssetError::InvalidFormat(format!(
                "truncated DX10 DDS header for '{}'",
                name
            )));
        }
        (read_u32_le(dds_bytes, 128)?, 148usize)
    } else if (pf_flags & DDPF_FOURCC) != 0 {
        let fmt = match fourcc {
            b"DXT1" => 71,           // DXGI_FORMAT_BC1_UNORM
            b"DXT3" => 74,           // DXGI_FORMAT_BC2_UNORM
            b"DXT5" => 77,           // DXGI_FORMAT_BC3_UNORM
            b"ATI1" | b"BC4U" => 80, // DXGI_FORMAT_BC4_UNORM
            b"ATI2" | b"BC5U" => 83, // DXGI_FORMAT_BC5_UNORM
            _ => {
                return Err(AssetError::InvalidFormat(format!(
                    "unsupported DDS FourCC {:?} for '{}'",
                    String::from_utf8_lossy(fourcc),
                    name
                )));
            }
        };
        (fmt, 128usize)
    } else if rgb_bit_count == 32 {
        let fmt = if r_mask == 0x00FF_0000 { 87 } else { 28 }; // BGRA8 vs RGBA8
        (fmt, 128usize)
    } else {
        return Err(AssetError::InvalidFormat(format!(
            "unsupported uncompressed DDS pixel format ({} bpp) for '{}'",
            rgb_bit_count, name
        )));
    };

    let (row_pitch, mip0_bytes) = compute_mip0_layout(dxgi_format, width, height, header_pitch)?;
    let data_end = data_start
        .checked_add(mip0_bytes)
        .ok_or_else(|| AssetError::InvalidFormat("DDS mip0 size overflow".into()))?;
    if data_end > dds_bytes.len() {
        return Err(AssetError::InvalidFormat(format!(
            "DDS '{}' mip-0 payload requires {} bytes (header+data={}), buffer only has {}",
            name,
            mip0_bytes,
            data_end,
            dds_bytes.len()
        )));
    }

    Ok(DdsSlice {
        name: name.to_string(),
        width,
        height,
        dxgi_format,
        mip_count,
        row_pitch,
        data: dds_bytes[data_start..data_end].to_vec(),
    })
}

fn compute_mip0_layout(
    dxgi_format: u32,
    width: u32,
    height: u32,
    header_pitch: u32,
) -> Result<(u32, usize), AssetError> {
    let blocks_x = width.div_ceil(4).max(1);
    let blocks_y = height.div_ceil(4).max(1);

    let (row_pitch, rows) = match dxgi_format {
        // 8 bytes per 4x4 block: BC1 (70..=72), BC4 (79..=81)
        70..=72 | 79..=81 => (
            blocks_x
                .checked_mul(8)
                .ok_or_else(|| AssetError::InvalidFormat("DDS row pitch overflow".into()))?,
            blocks_y,
        ),
        // 16 bytes per 4x4 block: BC2 (73..=75), BC3 (76..=78), BC5 (82..=84), BC6H (94..=96), BC7 (97..=99)
        73..=78 | 82..=84 | 94..=99 => (
            blocks_x
                .checked_mul(16)
                .ok_or_else(|| AssetError::InvalidFormat("DDS row pitch overflow".into()))?,
            blocks_y,
        ),
        // 32-bpp RGBA / BGRA / R10G10B10A2
        24..=32 | 87..=91 => (
            width
                .checked_mul(4)
                .ok_or_else(|| AssetError::InvalidFormat("DDS row pitch overflow".into()))?,
            height,
        ),
        // 8-bpp R8 / A8
        60..=65 => (width, height),
        _ => {
            if header_pitch > 0 {
                (header_pitch, height)
            } else {
                return Err(AssetError::InvalidFormat(format!(
                    "unknown DXGI format {} with zero pitch",
                    dxgi_format
                )));
            }
        }
    };

    let total = (row_pitch as usize)
        .checked_mul(rows as usize)
        .ok_or_else(|| AssetError::InvalidFormat("DDS mip0 byte size overflow".into()))?;
    Ok((row_pitch, total))
}

fn read_c_string(buf: &[u8], offset: usize, unicode: bool) -> Result<String, AssetError> {
    if offset >= buf.len() {
        return Err(AssetError::InvalidFormat(format!(
            "string offset {} out of bounds (len={})",
            offset,
            buf.len()
        )));
    }
    if unicode {
        let mut units = Vec::new();
        let mut p = offset;
        while p + 2 <= buf.len() {
            let ch = u16::from_le_bytes([buf[p], buf[p + 1]]);
            if ch == 0 {
                return Ok(String::from_utf16_lossy(&units));
            }
            units.push(ch);
            p += 2;
        }
        Err(AssetError::InvalidFormat(
            "unterminated UTF-16LE string".into(),
        ))
    } else {
        let rest = &buf[offset..];
        let nul = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| AssetError::InvalidFormat("unterminated ASCII string".into()))?;
        Ok(String::from_utf8_lossy(&rest[..nul]).into_owned())
    }
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, AssetError> {
    let slice = buf
        .get(off..off + 4)
        .ok_or_else(|| AssetError::InvalidFormat(format!("unexpected EOF reading u32 @ {}", off)))?;
    Ok(u32::from_le_bytes(slice.try_into().unwrap()))
}

fn read_u32_be(buf: &[u8], off: usize) -> Result<u32, AssetError> {
    let slice = buf
        .get(off..off + 4)
        .ok_or_else(|| AssetError::InvalidFormat(format!("unexpected EOF reading u32be @ {}", off)))?;
    Ok(u32::from_be_bytes(slice.try_into().unwrap()))
}

fn read_u64_le(buf: &[u8], off: usize) -> Result<u64, AssetError> {
    let slice = buf
        .get(off..off + 8)
        .ok_or_else(|| AssetError::InvalidFormat(format!("unexpected EOF reading u64 @ {}", off)))?;
    Ok(u64::from_le_bytes(slice.try_into().unwrap()))
}

fn read_i64_le(buf: &[u8], off: usize) -> Result<i64, AssetError> {
    let slice = buf
        .get(off..off + 8)
        .ok_or_else(|| AssetError::InvalidFormat(format!("unexpected EOF reading i64 @ {}", off)))?;
    Ok(i64::from_le_bytes(slice.try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::load_vanilla_ui_assets;
    use tempfile::tempdir;

    #[test]
    fn test_bhd_hash64_matches_verified_paths() {
        // Exact retail Nightreign data0 BHD5 hashes verified against ME3 cache.
        assert_eq!(
            bhd_hash64("/menu/01_common_h.sblytbnd.dcx"),
            0x93c5_5c9c_07a5_9a00
        );
        assert_eq!(
            bhd_hash64("menu\\01_Common_H.sblytbnd.DCX"),
            0x93c5_5c9c_07a5_9a00
        );
        assert_eq!(
            bhd_hash64("/menu/01_common_h.tpf.dcx"),
            0x8eae_3885_82b1_74d8
        );
        assert_eq!(bhd_hash64("/font/EU_Std/font.gfx"), 0x49f9_4b56_1bb0_0e9e);
        assert_eq!(
            bhd_hash64("/font/SimplifiedChinese/font.gfx"),
            0x8e5b_d6e8_ff93_90b7
        );
    }

    #[test]
    fn test_cng_aes128_ecb_nist_fips197_vector() {
        // NIST FIPS-197 Appendix B test vector.
        let key_b: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let expected_plain_b: [u8; 16] = [
            0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d, 0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37,
            0x07, 0x34,
        ];
        let cipher_b: [u8; 16] = [
            0x39, 0x25, 0x84, 0x1d, 0x02, 0xdc, 0x09, 0xfb, 0xdc, 0x11, 0x85, 0x97, 0x19, 0x6a,
            0x0b, 0x32,
        ];

        let dec_b = decrypt_aes128_ecb(&key_b, &cipher_b).expect("CNG AES-128-ECB decrypt");
        assert_eq!(dec_b.as_slice(), &expected_plain_b);

        // Multi-block ECB check (two identical blocks decrypt identically without IV chaining).
        let mut two_blocks = Vec::with_capacity(32);
        two_blocks.extend_from_slice(&cipher_b);
        two_blocks.extend_from_slice(&cipher_b);
        let dec_two = decrypt_aes128_ecb(&key_b, &two_blocks).expect("2-block ECB decrypt");
        assert_eq!(&dec_two[..16], &expected_plain_b);
        assert_eq!(&dec_two[16..32], &expected_plain_b);

        // NIST FIPS-197 Appendix C.1 AES-128 test vector.
        let key_c1: [u8; 16] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let expected_plain_c1: [u8; 16] = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        let cipher_c1: [u8; 16] = [
            0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4,
            0xc5, 0x5a,
        ];
        let dec_c1 = decrypt_aes128_ecb(&key_c1, &cipher_c1).expect("FIPS-197 C.1 decrypt");
        assert_eq!(dec_c1.as_slice(), &expected_plain_c1);
    }

    #[test]
    fn test_missing_or_corrupt_me3_cache_returns_none_without_panic() {
        let tmp = tempdir().unwrap();
        let missing_dir = tmp.path().join("does_not_exist");
        let game_dir = tmp.path().join("game");
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(game_dir.join("data0.bdt"), b"stub_bdt_data_0123456789").unwrap();

        // 1. Nonexistent cache directory.
        assert!(RetailArchiveReader::open_from_me3_cache(&game_dir, &missing_dir).is_err());
        assert!(load_vanilla_ui_assets(&game_dir, &missing_dir).is_none());

        // 2. Empty cache directory.
        let cache_dir = tmp.path().join("cache");
        fs::create_dir_all(&cache_dir).unwrap();
        assert!(RetailArchiveReader::open_from_me3_cache(&game_dir, &cache_dir).is_err());
        assert!(load_vanilla_ui_assets(&game_dir, &cache_dir).is_none());

        // 3. Multiple corrupt / truncated / bogus `.bhd.zz` files + temp files.
        fs::write(cache_dir.join("empty.bhd.zz"), b"").unwrap();
        fs::write(cache_dir.join("short.bhd.zz"), b"\x01\x02\x03").unwrap();
        fs::write(cache_dir.join("garbage.bhd.zz"), b"\x40\x00\x00\x00not_deflate_bytes").unwrap();
        fs::write(cache_dir.join(".tmpjunk"), b"ignored").unwrap();

        // Valid raw deflate containing truncated BHD5 header with out-of-bounds bucket offset.
        {
            use flate2::write::DeflateEncoder;
            use flate2::Compression;
            use std::io::Write;

            let mut fake_bhd = Vec::new();
            fake_bhd.extend_from_slice(b"BHD5");
            fake_bhd.extend_from_slice(&0x1ffu32.to_le_bytes());
            fake_bhd.extend_from_slice(&1u32.to_le_bytes());
            fake_bhd.extend_from_slice(&999_999u32.to_le_bytes()); // file_size
            fake_bhd.extend_from_slice(&500u32.to_le_bytes()); // bucket_count out of bounds
            fake_bhd.extend_from_slice(&36u32.to_le_bytes()); // bucket_offset
            fake_bhd.extend_from_slice(&4u32.to_le_bytes()); // salt_len
            fake_bhd.extend_from_slice(b"salt");

            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&fake_bhd).unwrap();
            let comp = enc.finish().unwrap();

            let mut zz = (fake_bhd.len() as u32).to_le_bytes().to_vec();
            zz.extend_from_slice(&comp);
            fs::write(cache_dir.join("corrupt_bounds.bhd.zz"), zz).unwrap();
        }

        assert!(RetailArchiveReader::open_from_me3_cache(&game_dir, &cache_dir).is_err());
        assert!(load_vanilla_ui_assets(&game_dir, &cache_dir).is_none());
    }

    #[test]
    fn test_dds_dx10_bc7_header_slice() {
        // Synthesize an 8x8 BC7_UNORM (DXGI_FORMAT = 98) DDS with 2 mips:
        // mip 0 = (8/4)*(8/4)*16 = 64 bytes (row_pitch = 32), mip 1 = 16 bytes.
        let mut dds = vec![0u8; 148 + 64 + 16];
        dds[0..4].copy_from_slice(b"DDS ");
        dds[4..8].copy_from_slice(&124u32.to_le_bytes()); // dwSize
        dds[12..16].copy_from_slice(&8u32.to_le_bytes()); // height
        dds[16..20].copy_from_slice(&8u32.to_le_bytes()); // width
        dds[28..32].copy_from_slice(&2u32.to_le_bytes()); // mip_count
        dds[76..80].copy_from_slice(&32u32.to_le_bytes()); // ddspf.dwSize
        dds[80..84].copy_from_slice(&0x4u32.to_le_bytes()); // DDPF_FOURCC
        dds[84..88].copy_from_slice(b"DX10");
        dds[128..132].copy_from_slice(&98u32.to_le_bytes()); // DXGI_FORMAT_BC7_UNORM

        for (i, b) in dds[148..148 + 64].iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(3);
        }
        // Distinctive sentinel in mip-1 that must NOT be included in mip-0 slice.
        for b in &mut dds[148 + 64..] {
            *b = 0xEE;
        }

        let slice = parse_dds_mip0("SB_In_Game_0", &dds).expect("DX10 BC7 DDS must parse");
        assert_eq!(slice.name, "SB_In_Game_0");
        assert_eq!(slice.width, 8);
        assert_eq!(slice.height, 8);
        assert_eq!(slice.dxgi_format, 98);
        assert_eq!(slice.mip_count, 2);
        assert_eq!(slice.row_pitch, 32);
        assert_eq!(slice.data.len(), 64);
        assert_eq!(slice.data[0], 0);
        assert_eq!(slice.data[63], 63u8.wrapping_mul(3));

        // Truncated mip-0 must error cleanly without panic.
        assert!(parse_dds_mip0("trunc", &dds[..148 + 32]).is_err());
    }
}
