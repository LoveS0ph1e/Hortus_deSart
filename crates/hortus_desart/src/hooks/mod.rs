pub mod feel;
pub mod menu;
pub mod parts;

/// Scans `haystack` for an IDA-style hex byte pattern supporting `?` and `??` wildcards.
///
/// Returns every starting byte offset in `haystack` where the pattern matches.
/// Returns an empty `Vec` if `pattern` is empty, malformed, or longer than `haystack`.
pub fn scan_aob(haystack: &[u8], pattern: &str) -> Vec<usize> {
    let Some(parsed) = parse_aob_pattern(pattern) else {
        return Vec::new();
    };
    if parsed.is_empty() || parsed.len() > haystack.len() {
        return Vec::new();
    }

    // Pick the longest contiguous non-wildcard run as a fast prefilter anchor.
    let (anchor_offset, anchor_bytes) = longest_literal_run(&parsed);
    let mut matches = Vec::new();
    let max_start = haystack.len() - parsed.len();

    if anchor_bytes.is_empty() {
        // Pure-wildcard pattern matches every valid start position.
        matches.extend(0..=max_start);
        return matches;
    }

    let first_byte = anchor_bytes[0];
    let anchor_len = anchor_bytes.len();
    let mut search_pos = anchor_offset;
    let search_end = max_start + anchor_offset;

    while search_pos <= search_end {
        let Some(rel) = haystack[search_pos..=search_end]
            .iter()
            .position(|&b| b == first_byte)
        else {
            break;
        };
        let anchor_pos = search_pos + rel;
        let start = anchor_pos - anchor_offset;

        if haystack[anchor_pos..anchor_pos + anchor_len] == anchor_bytes[..]
            && matches_pattern_at(&haystack[start..start + parsed.len()], &parsed)
        {
            matches.push(start);
        }

        search_pos = anchor_pos + 1;
    }

    matches
}

/// Resolves an x86-64 near relative `CALL rel32` (`0xE8 <i32>`) instruction at `call_offset`.
///
/// The returned offset is in the same coordinate space as `call_offset` (e.g. offset within
/// `code`, so adding `section_rva` yields the target RVA).
pub fn resolve_rel32_call(code: &[u8], call_offset: usize) -> Option<usize> {
    let end = call_offset.checked_add(5)?;
    if end > code.len() || code[call_offset] != 0xE8 {
        return None;
    }
    resolve_rip_rel32(code, call_offset + 1, end)
}

/// Resolves a RIP-relative signed `i32` displacement at `disp_offset` relative to `next_ip_offset`.
///
/// Used both for `CALL rel32` (`E8`) and RIP-relative global memory loads such as
/// `mov reg, [rip + disp32]` (`48 8B 05 <i32>`).
pub fn resolve_rip_rel32(
    code: &[u8],
    disp_offset: usize,
    next_ip_offset: usize,
) -> Option<usize> {
    let disp_end = disp_offset.checked_add(4)?;
    if disp_end > code.len() {
        return None;
    }
    let disp_bytes: [u8; 4] = code[disp_offset..disp_end].try_into().ok()?;
    let disp = i32::from_le_bytes(disp_bytes) as isize;
    let target = (next_ip_offset as isize).checked_add(disp)?;
    usize::try_from(target).ok()
}

/// Describes an executable `.text` section discovered in a mapped PE64 image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeSection {
    pub rva: usize,
    pub virtual_size: usize,
}

/// Parses mapped PE64 headers at `module_base` and returns all executable `.text` sections
/// in section-table order.
///
/// Note: `nightreign.exe` contains two `.text` sections (primary game code at `VA=0x1000`
/// and a secondary section at `VA=0x04A94000`). Returning all executable `.text` sections
/// lets callers enforce strict global `hits == 1` uniqueness across the entire executable.
///
/// # Safety
/// `module_base` must point to a valid mapped Windows PE64 image header in process memory.
pub(crate) unsafe fn enumerate_pe_text_sections(module_base: *const u8) -> Option<Vec<PeSection>> {
    if module_base.is_null() {
        return None;
    }

    // Validate DOS header ("MZ").
    if *module_base != b'M' || *module_base.add(1) != b'Z' {
        return None;
    }
    let e_lfanew = read_u32_le(module_base.add(0x3C)) as usize;
    if e_lfanew < 0x40 || e_lfanew > 0x10_000 {
        return None;
    }

    let nt = module_base.add(e_lfanew);
    // Validate NT signature ("PE\0\0").
    if *nt != b'P' || *nt.add(1) != b'E' || *nt.add(2) != 0 || *nt.add(3) != 0 {
        return None;
    }

    let num_sections = read_u16_le(nt.add(6)) as usize;
    let opt_header_size = read_u16_le(nt.add(20)) as usize;
    if num_sections == 0 || opt_header_size < 0x40 {
        return None;
    }

    // Validate PE32+ optional header magic (0x020B).
    let opt = nt.add(24);
    if read_u16_le(opt) != 0x020B {
        return None;
    }
    let size_of_image = read_u32_le(opt.add(56)) as usize;

    const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
    let sec_table = opt.add(opt_header_size);
    let mut sections = Vec::new();

    for idx in 0..num_sections {
        let entry = sec_table.add(idx * 40);
        let name = std::slice::from_raw_parts(entry, 8);
        let virtual_size = read_u32_le(entry.add(8)) as usize;
        let rva = read_u32_le(entry.add(12)) as usize;
        let raw_size = read_u32_le(entry.add(16)) as usize;
        let characteristics = read_u32_le(entry.add(36));

        let span = if virtual_size > 0 { virtual_size } else { raw_size };
        let is_text_name = name == b".text\0\0\0";
        let is_exec = (characteristics & IMAGE_SCN_MEM_EXECUTE) != 0;

        if is_text_name && is_exec && span > 0 && rva.saturating_add(span) <= size_of_image {
            sections.push(PeSection {
                rva,
                virtual_size: span,
            });
        }
    }

    if sections.is_empty() {
        None
    } else {
        Some(sections)
    }
}

unsafe fn read_u16_le(ptr: *const u8) -> u16 {
    let bytes = std::slice::from_raw_parts(ptr, 2);
    u16::from_le_bytes([bytes[0], bytes[1]])
}

unsafe fn read_u32_le(ptr: *const u8) -> u32 {
    let bytes = std::slice::from_raw_parts(ptr, 4);
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn parse_aob_pattern(pattern: &str) -> Option<Vec<Option<u8>>> {
    let mut parsed = Vec::new();
    for token in pattern.split_whitespace() {
        if token == "?" || token == "??" {
            parsed.push(None);
        } else if token.len() == 2 {
            let byte = u8::from_str_radix(token, 16).ok()?;
            parsed.push(Some(byte));
        } else {
            return None;
        }
    }
    Some(parsed)
}

fn longest_literal_run(parsed: &[Option<u8>]) -> (usize, Vec<u8>) {
    let mut best_start = 0usize;
    let mut best_len = 0usize;
    let mut cur_start = 0usize;
    let mut cur_len = 0usize;

    for (i, slot) in parsed.iter().enumerate() {
        if slot.is_some() {
            if cur_len == 0 {
                cur_start = i;
            }
            cur_len += 1;
            if cur_len > best_len {
                best_start = cur_start;
                best_len = cur_len;
            }
        } else {
            cur_len = 0;
        }
    }

    let bytes = parsed[best_start..best_start + best_len]
        .iter()
        .map(|b| b.expect("literal run contains only Some"))
        .collect();
    (best_start, bytes)
}

#[inline]
fn matches_pattern_at(window: &[u8], parsed: &[Option<u8>]) -> bool {
    window
        .iter()
        .zip(parsed.iter())
        .all(|(&actual, expected)| match expected {
            Some(b) => actual == *b,
            None => true,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_aob_scan_wildcards_and_uniqueness() {
        let code: Vec<u8> = vec![
            0x90, 0x90, // padding
            // First match at offset 2
            0x48, 0x8B, 0x05, 0x11, 0x22, 0x33, 0x04, 0x48, 0x85, 0xC0, 0x74, 0x1B,
            0xCC, // separator
            // Second match at offset 15 (different rel32 + short jump displacement)
            0x48, 0x8B, 0x05, 0xAA, 0xBB, 0xCC, 0x01, 0x48, 0x85, 0xC0, 0x74, 0x27,
            // Tail distinguishing only the second match
            0x48, 0x8B, 0x88, 0xE8, 0x74, 0x01, 0x00,
        ];

        // Ambiguous pattern hits twice with both `?` and `??` wildcard forms.
        let dual_hits = scan_aob(&code, "48 8B 05 ?? ? ?? ?? 48 85 C0 74 ?");
        assert_eq!(dual_hits, vec![2, 15]);

        // Extended pattern hits uniquely (hits == 1) at offset 15.
        let unique_hits = scan_aob(
            &code,
            "48 8B 05 ?? ?? ?? ?? 48 85 C0 74 ?? 48 8B 88 E8 74 01 00",
        );
        assert_eq!(unique_hits, vec![15]);

        // Invalid / empty / non-matching patterns return empty Vec without panicking.
        assert!(scan_aob(&code, "").is_empty());
        assert!(scan_aob(&code, "48 ZZ 05").is_empty());
        assert!(scan_aob(&code, "DE AD BE EF").is_empty());
    }

    #[test]
    fn test_resolve_rel32_call_signed_offset() {
        // Synthetic buffer representing code at base offset 0x0:
        // Offset 0x10: E8 44 E6 3B 00  -> next_ip = 0x15, rel = +0x003BE644 -> target = 0x003BE659
        // Offset 0x20: E8 0C DC 71 FF  -> next_ip = 0x25, rel = -0x008E23F4 -> underflow on small base
        // Offset 0x30: E8 E0 FF FF FF  -> next_ip = 0x35, rel = -0x20       -> target = 0x15
        let mut buf = vec![0x90u8; 0x40];

        // Positive rel32 call at 0x10
        buf[0x10] = 0xE8;
        buf[0x11..0x15].copy_from_slice(&(0x003B_E644i32).to_le_bytes());
        assert_eq!(resolve_rel32_call(&buf, 0x10), Some(0x15 + 0x003B_E644));

        // Negative rel32 call at 0x30 jumping backwards by -0x20 to 0x15
        buf[0x30] = 0xE8;
        buf[0x31..0x35].copy_from_slice(&(-0x20i32).to_le_bytes());
        assert_eq!(resolve_rel32_call(&buf, 0x30), Some(0x15));

        // Negative rel32 underflowing below 0 returns None safely
        buf[0x20] = 0xE8;
        buf[0x21..0x25].copy_from_slice(&(-0x008E_23F4i32).to_le_bytes());
        assert_eq!(resolve_rel32_call(&buf, 0x20), None);

        // Non-E8 opcode returns None
        assert_eq!(resolve_rel32_call(&buf, 0x00), None);

        // Out-of-bounds offset returns None
        assert_eq!(resolve_rel32_call(&buf, 0x3D), None);
    }

    #[test]
    fn test_resolve_rip_rel32_global_load() {
        // Real verified instruction at RVA 0x001F058F:
        // 48 8B 05 12 EB A1 03  (mov rax, [rip + 0x03A1EB12]) -> 0x001F0596 + 0x03A1EB12 = 0x03C0F0A8
        let instr = [0x48u8, 0x8B, 0x05, 0x12, 0xEB, 0xA1, 0x03];
        let base_rva = 0x001F_058Fusize;
        let rel_target = resolve_rip_rel32(&instr, 3, 7).unwrap();
        assert_eq!(base_rva + rel_target, 0x03C0_F0A8);

        // Negative RIP displacement
        let neg_instr = [0x48u8, 0x8B, 0x05, 0xF0, 0xFF, 0xFF, 0xFF]; // -16
        assert_eq!(resolve_rip_rel32(&neg_instr, 3, 7 + 0x100), Some(0xF7));
    }
}
