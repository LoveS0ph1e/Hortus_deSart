//! Plugin-owned DX12 texture uploader supporting hardware BC7 DDS textures (zero CPU decode),
//! static RGBA8 PNG uploads, and synchronized in-place dynamic RGBA8 updates for `LazyGlyphAtlas`.

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::ptr;

use hudhook::imgui::TextureId;
use hudhook::RenderContext;
use thiserror::Error;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_BC7_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::System::Threading::{
    CreateEventExW, WaitForSingleObjectEx, CREATE_EVENT, EVENT_ALL_ACCESS,
};

/// D3D12 required row pitch alignment (`D3D12_TEXTURE_DATA_PITCH_ALIGNMENT = 256`).
pub const D3D12_ROW_PITCH_ALIGNMENT: u32 = 256;
/// BC7 compression block dimension (`4x4` pixels).
pub const BC7_BLOCK_DIM: u32 = 4;
/// BC7 compressed block size (`16` bytes per `4x4` block).
pub const BC7_BYTES_PER_BLOCK: u32 = 16;
/// `DXGI_FORMAT_BC7_UNORM` numeric value (`98`).
pub const DXGI_FORMAT_BC7_UNORM_RAW: u32 = 98;
/// `DXGI_FORMAT_BC7_UNORM_SRGB` numeric value (`99`).
pub const DXGI_FORMAT_BC7_UNORM_SRGB_RAW: u32 = 99;

#[derive(Debug, Error)]
pub enum Dx12Error {
    #[error("DX12 device not available from hudhook RenderContext")]
    NoDx12Device,
    #[error("invalid texture dimensions {width}x{height}: {reason}")]
    InvalidDimensions {
        width: u32,
        height: u32,
        reason: &'static str,
    },
    #[error("unsupported BC7 DXGI format {dxgi_format} (expected 98 BC7_UNORM or 99 BC7_UNORM_SRGB)")]
    UnsupportedFormat { dxgi_format: u32 },
    #[error("invalid source row pitch {row_pitch} (minimum required row bytes: {min_row_bytes})")]
    InvalidRowPitch { row_pitch: u32, min_row_bytes: u32 },
    #[error("texture payload too small: expected at least {expected} bytes, got {actual} bytes")]
    PayloadTooSmall { expected: usize, actual: usize },
    #[error("unknown TextureId {0} in Dx12TexturePool")]
    UnknownTextureId(usize),
    #[error("texture dimension mismatch: expected {expected_w}x{expected_h}, got {actual_w}x{actual_h}")]
    DimensionMismatch {
        expected_w: u32,
        expected_h: u32,
        actual_w: u32,
        actual_h: u32,
    },
    #[error("texture format mismatch: expected {expected}")]
    FormatMismatch { expected: &'static str },
    #[error("Direct3D 12 error: {0}")]
    Win32(#[from] windows::core::Error),
}

/// Aligns a byte count upward to the next multiple of 256 (`D3D12_TEXTURE_DATA_PITCH_ALIGNMENT`).
#[inline]
pub const fn align_up_256(bytes: u32) -> u32 {
    bytes.div_ceil(D3D12_ROW_PITCH_ALIGNMENT) * D3D12_ROW_PITCH_ALIGNMENT
}

/// Returns the number of 4x4 BC7 block columns for a texture of width `width`.
#[inline]
pub const fn bc7_block_columns(width: u32) -> u32 {
    width.div_ceil(BC7_BLOCK_DIM)
}

/// Returns the number of 4x4 BC7 block rows for a texture of height `height`.
#[inline]
pub const fn bc7_block_rows(height: u32) -> u32 {
    height.div_ceil(BC7_BLOCK_DIM)
}

/// Returns tightly packed bytes per BC7 block row (`width.div_ceil(4) * 16`).
#[inline]
pub const fn bc7_row_bytes(width: u32) -> u32 {
    bc7_block_columns(width) * BC7_BYTES_PER_BLOCK
}

/// Returns the 256-byte aligned D3D12 row pitch for a BC7 texture of width `width`.
#[inline]
pub const fn bc7_aligned_row_pitch(width: u32) -> u32 {
    align_up_256(bc7_row_bytes(width))
}

/// Returns the total upload staging buffer size in bytes for a BC7 mip-0 image.
#[inline]
pub const fn bc7_upload_buffer_size(width: u32, height: u32) -> u64 {
    (bc7_block_rows(height) as u64) * (bc7_aligned_row_pitch(width) as u64)
}

/// Returns tightly packed bytes per RGBA8 pixel row (`width * 4`).
#[inline]
pub const fn rgba8_row_bytes(width: u32) -> u32 {
    width * 4
}

/// Returns the 256-byte aligned D3D12 row pitch for an RGBA8 texture of width `width`.
#[inline]
pub const fn rgba8_aligned_row_pitch(width: u32) -> u32 {
    align_up_256(rgba8_row_bytes(width))
}

/// Returns the total upload staging buffer size in bytes for an RGBA8 mip-0 image.
#[inline]
pub const fn rgba8_upload_buffer_size(width: u32, height: u32) -> u64 {
    (height as u64) * (rgba8_aligned_row_pitch(width) as u64)
}

/// Validates a BC7 DXGI format value (`98` = `BC7_UNORM`, `99` = `BC7_UNORM_SRGB`).
///
/// Both variants return `DXGI_FORMAT_BC7_UNORM` for texture/SRV creation so that the patched
/// DX12 ImGui pixel shader receives sRGB-encoded samples identically to `R8G8B8A8_UNORM` PNGs
/// and applies its own exact SDR / HDR10 PQ / scRGB EOTF without double-gamma darkening.
pub fn resolve_bc7_dxgi_format(dxgi_format: u32) -> Result<DXGI_FORMAT, Dx12Error> {
    match dxgi_format {
        DXGI_FORMAT_BC7_UNORM_RAW | DXGI_FORMAT_BC7_UNORM_SRGB_RAW => Ok(DXGI_FORMAT_BC7_UNORM),
        other => Err(Dx12Error::UnsupportedFormat { dxgi_format: other }),
    }
}

/// Copies `row_count` rows of `row_bytes` from a `src_row_pitch`-strided source into a
/// `dst_row_pitch`-strided destination (zero-filling inter-row alignment padding).
pub fn copy_strided_rows(
    src: &[u8],
    src_row_pitch: usize,
    dst: &mut [u8],
    dst_row_pitch: usize,
    row_bytes: usize,
    row_count: usize,
) -> Result<(), Dx12Error> {
    if row_count == 0 || row_bytes == 0 {
        return Ok(());
    }
    if src_row_pitch < row_bytes {
        return Err(Dx12Error::InvalidRowPitch {
            row_pitch: src_row_pitch as u32,
            min_row_bytes: row_bytes as u32,
        });
    }
    let min_src = (row_count - 1) * src_row_pitch + row_bytes;
    if src.len() < min_src {
        return Err(Dx12Error::PayloadTooSmall {
            expected: min_src,
            actual: src.len(),
        });
    }
    let min_dst = (row_count - 1) * dst_row_pitch + row_bytes;
    if dst.len() < min_dst {
        return Err(Dx12Error::PayloadTooSmall {
            expected: min_dst,
            actual: dst.len(),
        });
    }

    if src_row_pitch == dst_row_pitch && src_row_pitch == row_bytes {
        let total = row_bytes * row_count;
        dst[..total].copy_from_slice(&src[..total]);
    } else {
        for r in 0..row_count {
            let s_off = r * src_row_pitch;
            let d_off = r * dst_row_pitch;
            dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
            if dst_row_pitch > row_bytes && d_off + dst_row_pitch <= dst.len() {
                dst[d_off + row_bytes..d_off + dst_row_pitch].fill(0);
            }
        }
    }

    Ok(())
}

struct FenceEvent(HANDLE);

// Win32 manual/auto-reset event HANDLEs can safely be moved/waited across threads under `&mut` sync.
unsafe impl Send for FenceEvent {}
unsafe impl Sync for FenceEvent {}

impl Drop for FenceEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct ManagedTexture {
    resource: ID3D12Resource,
    width: u32,
    height: u32,
    is_rgba8: bool,
    state: D3D12_RESOURCE_STATES,
    /// Persistent reusable upload buffer allocated on demand for dynamic `update_rgba8` textures.
    staging_buffer: Option<ID3D12Resource>,
}

/// Self-managed DX12 texture uploader and resource pool.
///
/// Owns all plugin GPU textures (`SB_In_Game_0`, `SB_In_Game_1`, `LazyGlyphAtlas`,
/// `appearance_icon.png`, and per-skin `preview`/`portrait`/`backdrop`/`origin_logo` PNGs),
/// uploads directly via a dedicated DX12 copy queue + fence, and registers SRVs inside
/// `hudhook`'s shader-visible descriptor heap.
pub struct Dx12TexturePool {
    device: ID3D12Device,
    upload_queue: ID3D12CommandQueue,
    command_allocator: ID3D12CommandAllocator,
    command_list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    fence_event: FenceEvent,
    next_fence_value: u64,
    textures: HashMap<usize, ManagedTexture>,
}

// All D3D12 COM objects are thread-safe to transfer; mutating methods take `&mut self`.
unsafe impl Send for Dx12TexturePool {}
unsafe impl Sync for Dx12TexturePool {}

impl Dx12TexturePool {
    /// Constructs a [`Dx12TexturePool`] from `hudhook`'s active DX12 [`RenderContext`].
    pub fn from_render_context(render_ctx: &dyn RenderContext) -> Result<Self, Dx12Error> {
        let device = render_ctx.dx12_device().ok_or(Dx12Error::NoDx12Device)?;
        Self::new(device)
    }

    /// Constructs a [`Dx12TexturePool`] directly from an `ID3D12Device`.
    pub fn new(device: ID3D12Device) -> Result<Self, Dx12Error> {
        let upload_queue: ID3D12CommandQueue = unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                Priority: 0,
                Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
                NodeMask: 0,
            })
        }?;

        let command_allocator: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }?;

        let command_list: ID3D12GraphicsCommandList = unsafe {
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &command_allocator, None)
        }?;
        unsafe { command_list.Close()? };

        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }?;
        let event = unsafe {
            CreateEventExW(None, PCWSTR::null(), CREATE_EVENT(0), EVENT_ALL_ACCESS.0)
        }?;

        Ok(Self {
            device,
            upload_queue,
            command_allocator,
            command_list,
            fence,
            fence_event: FenceEvent(event),
            next_fence_value: 1,
            textures: HashMap::new(),
        })
    }

    /// Returns the number of textures currently managed by this pool.
    pub fn len(&self) -> usize {
        self.textures.len()
    }

    /// Returns `true` if no textures have been uploaded yet.
    pub fn is_empty(&self) -> bool {
        self.textures.is_empty()
    }

    /// Uploads a hardware BC7 DDS mip-0 payload (`dxgi_format` `98` or `99`) directly into a
    /// plugin-owned `ID3D12Resource` with 256-byte row-pitch alignment and ZERO CPU BC7 decoding.
    ///
    /// Pass `src_row_pitch = 0` to assume tightly packed BC7 block rows (`width.div_ceil(4) * 16`).
    pub fn upload_bc7_dds(
        &mut self,
        render_ctx: &mut dyn RenderContext,
        width: u32,
        height: u32,
        dxgi_format: u32,
        src_row_pitch: u32,
        mip0_data: &[u8],
    ) -> Result<TextureId, Dx12Error> {
        if width == 0 || height == 0 {
            return Err(Dx12Error::InvalidDimensions {
                width,
                height,
                reason: "width and height must be non-zero",
            });
        }
        if width % BC7_BLOCK_DIM != 0 || height % BC7_BLOCK_DIM != 0 {
            return Err(Dx12Error::InvalidDimensions {
                width,
                height,
                reason: "BC7 texture dimensions must be multiples of 4",
            });
        }

        let format = resolve_bc7_dxgi_format(dxgi_format)?;
        let row_bytes = bc7_row_bytes(width);
        let row_count = bc7_block_rows(height);
        let effective_src_pitch = if src_row_pitch == 0 {
            row_bytes
        } else {
            src_row_pitch
        };
        let aligned_pitch = bc7_aligned_row_pitch(width);
        let upload_bytes = bc7_upload_buffer_size(width, height);

        let resource = self.create_texture2d(width, height, format)?;
        let staging = self.create_upload_buffer(upload_bytes)?;

        self.write_upload_buffer(
            &staging,
            upload_bytes as usize,
            mip0_data,
            effective_src_pitch as usize,
            aligned_pitch as usize,
            row_bytes as usize,
            row_count as usize,
        )?;

        self.execute_texture_copy(
            &resource,
            D3D12_RESOURCE_STATE_COPY_DEST,
            &staging,
            format,
            width,
            height,
            aligned_pitch,
        )?;

        let srv_desc = make_2d_srv_desc(format);
        let tex_id = render_ctx.register_dx12_texture(resource.clone(), &srv_desc, width, height)?;

        self.textures.insert(
            tex_id.id(),
            ManagedTexture {
                resource,
                width,
                height,
                is_rgba8: false,
                state: D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                staging_buffer: None,
            },
        );

        Ok(tex_id)
    }

    /// Uploads a straight-alpha RGBA8 image (e.g. PNG icon/portrait/backdrop/logo or initial
    /// `1024x1024` `LazyGlyphAtlas`) into a plugin-owned `ID3D12Resource`.
    pub fn upload_rgba8(
        &mut self,
        render_ctx: &mut dyn RenderContext,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<TextureId, Dx12Error> {
        if width == 0 || height == 0 {
            return Err(Dx12Error::InvalidDimensions {
                width,
                height,
                reason: "width and height must be non-zero",
            });
        }

        let row_bytes = rgba8_row_bytes(width);
        let aligned_pitch = rgba8_aligned_row_pitch(width);
        let upload_bytes = rgba8_upload_buffer_size(width, height);

        let resource = self.create_texture2d(width, height, DXGI_FORMAT_R8G8B8A8_UNORM)?;
        let staging = self.create_upload_buffer(upload_bytes)?;

        self.write_upload_buffer(
            &staging,
            upload_bytes as usize,
            rgba,
            row_bytes as usize,
            aligned_pitch as usize,
            row_bytes as usize,
            height as usize,
        )?;

        self.execute_texture_copy(
            &resource,
            D3D12_RESOURCE_STATE_COPY_DEST,
            &staging,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            width,
            height,
            aligned_pitch,
        )?;

        let srv_desc = make_2d_srv_desc(DXGI_FORMAT_R8G8B8A8_UNORM);
        let tex_id = render_ctx.register_dx12_texture(resource.clone(), &srv_desc, width, height)?;

        self.textures.insert(
            tex_id.id(),
            ManagedTexture {
                resource,
                width,
                height,
                is_rgba8: true,
                state: D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                staging_buffer: None,
            },
        );

        Ok(tex_id)
    }

    /// Updates an existing RGBA8 texture in-place (designed for `1024x1024` `LazyGlyphAtlas`
    /// when `dirty == true`). Reuses a cached staging upload buffer and synchronizes via GPU
    /// fence so zero GPU race or per-update allocation occurs.
    pub fn update_rgba8(
        &mut self,
        texture_id: TextureId,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), Dx12Error> {
        let (resource, prev_state, existing_staging) = {
            let tex = self
                .textures
                .get(&texture_id.id())
                .ok_or(Dx12Error::UnknownTextureId(texture_id.id()))?;
            if !tex.is_rgba8 {
                return Err(Dx12Error::FormatMismatch {
                    expected: "R8G8B8A8_UNORM",
                });
            }
            if tex.width != width || tex.height != height {
                return Err(Dx12Error::DimensionMismatch {
                    expected_w: tex.width,
                    expected_h: tex.height,
                    actual_w: width,
                    actual_h: height,
                });
            }
            (tex.resource.clone(), tex.state, tex.staging_buffer.clone())
        };

        let row_bytes = rgba8_row_bytes(width);
        let aligned_pitch = rgba8_aligned_row_pitch(width);
        let upload_bytes = rgba8_upload_buffer_size(width, height);

        let staging = match existing_staging {
            Some(buf) => buf,
            None => {
                let buf = self.create_upload_buffer(upload_bytes)?;
                if let Some(tex) = self.textures.get_mut(&texture_id.id()) {
                    tex.staging_buffer = Some(buf.clone());
                }
                buf
            }
        };

        self.write_upload_buffer(
            &staging,
            upload_bytes as usize,
            rgba,
            row_bytes as usize,
            aligned_pitch as usize,
            row_bytes as usize,
            height as usize,
        )?;

        self.execute_texture_copy(
            &resource,
            prev_state,
            &staging,
            DXGI_FORMAT_R8G8B8A8_UNORM,
            width,
            height,
            aligned_pitch,
        )?;

        if let Some(tex) = self.textures.get_mut(&texture_id.id()) {
            tex.state = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        }

        Ok(())
    }

    fn create_texture2d(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<ID3D12Resource, Dx12Error> {
        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            self.device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                    MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                    CreationNodeMask: 0,
                    VisibleNodeMask: 0,
                },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Alignment: 0,
                    Width: width as u64,
                    Height: height,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                    Flags: D3D12_RESOURCE_FLAG_NONE,
                },
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut resource,
            )?;
        }
        Ok(resource.expect("CreateCommittedResource succeeded with None"))
    }

    fn create_upload_buffer(&self, byte_size: u64) -> Result<ID3D12Resource, Dx12Error> {
        let mut buffer: Option<ID3D12Resource> = None;
        unsafe {
            self.device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_UPLOAD,
                    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                    MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                    CreationNodeMask: 0,
                    VisibleNodeMask: 0,
                },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Alignment: 0,
                    Width: byte_size.max(256),
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_UNKNOWN,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    Flags: D3D12_RESOURCE_FLAG_NONE,
                },
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut buffer,
            )?;
        }
        Ok(buffer.expect("CreateCommittedResource upload buffer succeeded with None"))
    }

    #[allow(clippy::too_many_arguments)]
    fn write_upload_buffer(
        &self,
        staging: &ID3D12Resource,
        staging_len: usize,
        src: &[u8],
        src_row_pitch: usize,
        dst_row_pitch: usize,
        row_bytes: usize,
        row_count: usize,
    ) -> Result<(), Dx12Error> {
        unsafe {
            let mut mapped_ptr = ptr::null_mut();
            staging.Map(0, None, Some(&mut mapped_ptr))?;
            let dst_slice = std::slice::from_raw_parts_mut(mapped_ptr as *mut u8, staging_len);
            let copy_res = copy_strided_rows(
                src,
                src_row_pitch,
                dst_slice,
                dst_row_pitch,
                row_bytes,
                row_count,
            );
            staging.Unmap(0, None);
            copy_res
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_texture_copy(
        &mut self,
        texture: &ID3D12Resource,
        current_state: D3D12_RESOURCE_STATES,
        staging: &ID3D12Resource,
        format: DXGI_FORMAT,
        width: u32,
        height: u32,
        aligned_row_pitch: u32,
    ) -> Result<(), Dx12Error> {
        unsafe {
            self.command_allocator.Reset()?;
            self.command_list.Reset(&self.command_allocator, None)?;

            let pre_barrier = if current_state != D3D12_RESOURCE_STATE_COPY_DEST {
                let b = make_transition_barrier(
                    texture,
                    current_state,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                self.command_list.ResourceBarrier(&[b.clone()]);
                Some(b)
            } else {
                None
            };

            let dst_location = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(texture.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };

            let src_location = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(staging.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: width,
                            Height: height,
                            Depth: 1,
                            RowPitch: aligned_row_pitch,
                        },
                    },
                },
            };

            self.command_list
                .CopyTextureRegion(&dst_location, 0, 0, 0, &src_location, None);

            let post_barrier = make_transition_barrier(
                texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
            );
            self.command_list.ResourceBarrier(&[post_barrier.clone()]);
            self.command_list.Close()?;

            let cmd_list: ID3D12CommandList = self.command_list.cast()?;
            self.upload_queue.ExecuteCommandLists(&[Some(cmd_list)]);

            let fence_val = self.next_fence_value;
            self.next_fence_value = self.next_fence_value.wrapping_add(1).max(1);
            self.upload_queue.Signal(&self.fence, fence_val)?;
            if self.fence.GetCompletedValue() < fence_val {
                self.fence.SetEventOnCompletion(fence_val, self.fence_event.0)?;
                WaitForSingleObjectEx(self.fence_event.0, u32::MAX, false);
            }

            if let Some(b) = pre_barrier {
                drop_transition_barrier(b);
            }
            drop_transition_barrier(post_barrier);
            let _ = ManuallyDrop::into_inner(src_location.pResource);
            let _ = ManuallyDrop::into_inner(dst_location.pResource);
        }

        Ok(())
    }
}

fn make_2d_srv_desc(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    }
}

fn make_transition_barrier(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: ManuallyDrop::new(Some(resource.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn drop_transition_barrier(barrier: D3D12_RESOURCE_BARRIER) {
    let transition = ManuallyDrop::into_inner(unsafe { barrier.Anonymous.Transition });
    let _ = ManuallyDrop::into_inner(transition.pResource);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dx12_texture_pool_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Dx12TexturePool>();
    }

    #[test]
    fn test_align_up_256_boundaries() {
        assert_eq!(align_up_256(0), 0);
        assert_eq!(align_up_256(1), 256);
        assert_eq!(align_up_256(16), 256);
        assert_eq!(align_up_256(255), 256);
        assert_eq!(align_up_256(256), 256);
        assert_eq!(align_up_256(257), 512);
        assert_eq!(align_up_256(16_384), 16_384);
    }

    #[test]
    fn test_bc7_block_pitch_and_row_count_math() {
        // Retail SB_In_Game_0/1: 4096x4096 BC7 -> 1024x1024 blocks, 16384 B/row (already 256-aligned).
        assert_eq!(bc7_block_columns(4096), 1024);
        assert_eq!(bc7_block_rows(4096), 1024);
        assert_eq!(bc7_row_bytes(4096), 16_384);
        assert_eq!(bc7_aligned_row_pitch(4096), 16_384);
        assert_eq!(bc7_upload_buffer_size(4096, 4096), 16_777_216);

        // Non-256-aligned BC7 width: 100x20 -> 25x5 blocks -> 400 B/row -> aligned to 512 B/row.
        assert_eq!(bc7_block_columns(100), 25);
        assert_eq!(bc7_block_rows(20), 5);
        assert_eq!(bc7_row_bytes(100), 400);
        assert_eq!(bc7_aligned_row_pitch(100), 512);
        assert_eq!(bc7_upload_buffer_size(100, 20), 5 * 512);

        // Minimal 4x4 single block: 16 B/row -> aligned to 256 B/row.
        assert_eq!(bc7_row_bytes(4), 16);
        assert_eq!(bc7_aligned_row_pitch(4), 256);
        assert_eq!(bc7_upload_buffer_size(4, 4), 256);

        // Non-multiple-of-4 helper ceiling math: 5x9 -> 2x3 blocks -> 32 B/row -> 256 B/row.
        assert_eq!(bc7_block_columns(5), 2);
        assert_eq!(bc7_block_rows(9), 3);
        assert_eq!(bc7_row_bytes(5), 32);
        assert_eq!(bc7_aligned_row_pitch(5), 256);
    }

    #[test]
    fn test_rgba8_pitch_and_bc7_format_validation() {
        // 1024x1024 LazyGlyphAtlas: 4096 B/row (exact multiple of 256), 4 MiB total.
        assert_eq!(rgba8_row_bytes(1024), 4096);
        assert_eq!(rgba8_aligned_row_pitch(1024), 4096);
        assert_eq!(rgba8_upload_buffer_size(1024, 1024), 4 * 1024 * 1024);

        // Odd width 51x10 -> 204 B/row -> aligned to 256 B/row.
        assert_eq!(rgba8_row_bytes(51), 204);
        assert_eq!(rgba8_aligned_row_pitch(51), 256);
        assert_eq!(rgba8_upload_buffer_size(51, 10), 2560);

        // BC7_UNORM (98) and BC7_UNORM_SRGB (99) both normalize to DXGI_FORMAT_BC7_UNORM.
        assert_eq!(
            resolve_bc7_dxgi_format(DXGI_FORMAT_BC7_UNORM_RAW).unwrap(),
            DXGI_FORMAT_BC7_UNORM
        );
        assert_eq!(
            resolve_bc7_dxgi_format(DXGI_FORMAT_BC7_UNORM_SRGB_RAW).unwrap(),
            DXGI_FORMAT_BC7_UNORM
        );
        assert!(resolve_bc7_dxgi_format(28).is_err());
    }

    #[test]
    fn test_copy_strided_rows_pads_and_validates_bounds() {
        // 2 rows of 16 bytes copied into 256-byte pitched destination.
        let mut src = vec![0u8; 32];
        src[0..16].fill(0xAA);
        src[16..32].fill(0xBB);

        let mut dst = vec![0xFFu8; 512];
        copy_strided_rows(&src, 16, &mut dst, 256, 16, 2).unwrap();

        assert!(dst[0..16].iter().all(|&b| b == 0xAA));
        assert!(dst[16..256].iter().all(|&b| b == 0x00));
        assert!(dst[256..272].iter().all(|&b| b == 0xBB));
        assert!(dst[272..512].iter().all(|&b| b == 0x00));

        // Truncated source must fail cleanly.
        assert!(matches!(
            copy_strided_rows(&src[..20], 16, &mut dst, 256, 16, 2),
            Err(Dx12Error::PayloadTooSmall { .. })
        ));
    }

    #[test]
    fn test_dx12_pool_live_bc7_and_dynamic_rgba8_upload() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;

        let mut device: Option<ID3D12Device> = None;
        let ok = unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.is_ok();
        let Some(device) = device.filter(|_| ok) else {
            return;
        };

        struct TestRenderCtx {
            device: ID3D12Device,
            srv_heap: ID3D12DescriptorHeap,
            registered: Vec<ID3D12Resource>,
        }

        impl RenderContext for TestRenderCtx {
            fn load_texture(
                &mut self,
                _data: &[u8],
                _width: u32,
                _height: u32,
            ) -> windows::core::Result<TextureId> {
                unimplemented!()
            }

            fn replace_texture(
                &mut self,
                _texture_id: TextureId,
                _data: &[u8],
                _width: u32,
                _height: u32,
            ) -> windows::core::Result<()> {
                unimplemented!()
            }

            fn dx12_device(&self) -> Option<ID3D12Device> {
                Some(self.device.clone())
            }

            fn register_dx12_texture(
                &mut self,
                resource: ID3D12Resource,
                srv_desc: &D3D12_SHADER_RESOURCE_VIEW_DESC,
                _width: u32,
                _height: u32,
            ) -> windows::core::Result<TextureId> {
                let idx = self.registered.len();
                let inc = unsafe {
                    self.device
                        .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                };
                let start = unsafe { self.srv_heap.GetCPUDescriptorHandleForHeapStart() };
                let handle = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: start.ptr + idx * (inc as usize),
                };
                unsafe {
                    self.device
                        .CreateShaderResourceView(&resource, Some(srv_desc), handle);
                }
                self.registered.push(resource);
                Ok(TextureId::from(idx))
            }
        }

        let srv_heap: ID3D12DescriptorHeap = unsafe {
            device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })
                .expect("CreateDescriptorHeap failed")
        };

        let mut ctx = TestRenderCtx {
            device,
            srv_heap,
            registered: Vec::new(),
        };

        let mut pool = Dx12TexturePool::from_render_context(&ctx)
            .expect("Dx12TexturePool::from_render_context must succeed");

        // 1. Hardware BC7 DDS upload (non-256-aligned width: 100x20 -> 25x5 blocks = 2000 B).
        let bc7_payload = vec![0x5Au8; (bc7_row_bytes(100) * bc7_block_rows(20)) as usize];
        let bc7_id = pool
            .upload_bc7_dds(&mut ctx, 100, 20, DXGI_FORMAT_BC7_UNORM_SRGB_RAW, 0, &bc7_payload)
            .expect("BC7 DDS GPU upload must succeed");
        assert_eq!(bc7_id.id(), 0);

        // 2. RGBA8 upload + two synchronized in-place dynamic updates (simulating LazyGlyphAtlas).
        let mut atlas_pixels = vec![0u8; 64 * 64 * 4];
        let atlas_id = pool
            .upload_rgba8(&mut ctx, 64, 64, &atlas_pixels)
            .expect("RGBA8 initial upload must succeed");
        assert_eq!(atlas_id.id(), 1);

        atlas_pixels.fill(0xFF);
        pool.update_rgba8(atlas_id, 64, 64, &atlas_pixels)
            .expect("First in-place RGBA8 update must succeed");
        atlas_pixels.fill(0x80);
        pool.update_rgba8(atlas_id, 64, 64, &atlas_pixels)
            .expect("Second in-place RGBA8 update must reuse staging buffer cleanly");

        // 3. Updating a BC7 texture with update_rgba8 must return FormatMismatch cleanly.
        assert!(matches!(
            pool.update_rgba8(bc7_id, 100, 20, &vec![0u8; 100 * 20 * 4]),
            Err(Dx12Error::FormatMismatch { .. })
        ));
    }
}
