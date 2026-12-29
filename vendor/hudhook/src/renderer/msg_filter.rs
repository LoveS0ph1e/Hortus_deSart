//! Window message category filter for `hudhook`.

use bitflags::bitflags;
use windows::Win32::UI::WindowsAndMessaging::*;

bitflags! {
    /// Bitflag for specifying coarse categories of window messages to filter.
    ///
    /// For fine-grained per-message filtering (e.g., blocking mouse clicks only
    /// inside an overlay panel while passing WASD and viewport clicks to the game),
    /// prefer [`ImguiRenderLoop::should_block_message`](crate::ImguiRenderLoop::should_block_message).
    #[repr(transparent)]
    pub struct MessageFilter: u32 {
        /// Blocks keyboard input event messages.
        const InputKeyboard = 1u32 << 0;
        /// Blocks mouse input event messages.
        const InputMouse = 1u32 << 1;
        /// Blocks raw input event messages.
        const InputRaw = 1u32 << 2;

        /// Blocks window gain/lose focus event messages.
        const WindowFocus = 1u32 << 8;
        /// Blocks window control event messages like move, resize, minimize, etc.
        const WindowControl = 1u32 << 9;
        /// Blocks window close messages.
        const WindowClose = 1u32 << 10;

        /// Blocks messages ID from 0 to `WM_USER` - 1.
        const RangeSystemDefined = 1u32 << 28;
        /// Blocks messages ID from `WM_USER` to `WM_APP` - 1.
        const RangePrivateReserved = 1u32 << 29;
        /// Blocks messages ID from `WM_APP` to `0xBFFF`.
        const RangeAppPrivate = 1u32 << 30;
        /// Blocks messages ID from `0xC000` to `0xFFFF`.
        const RangeAppRegistered = 1u32 << 31;

        /// Blocks keyboard, mouse, and raw input messages.
        const InputAll = Self::InputKeyboard.bits() | Self::InputMouse.bits() | Self::InputRaw.bits();
        /// Blocks window focus, control, and close messages.
        const WindowAll = Self::WindowFocus.bits() | Self::WindowControl.bits() | Self::WindowClose.bits();
    }
}

impl MessageFilter {
    /// Check whether the message ID is blocked by this filter.
    pub(crate) fn is_blocking(&self, message_id: u32) -> bool {
        if match message_id {
            0x0000..=0x03FF => self.contains(Self::RangeSystemDefined),
            WM_USER..=0x7FFF => self.contains(Self::RangePrivateReserved),
            WM_APP..=0xBFFF => self.contains(Self::RangeAppPrivate),
            0xC000..=0xFFFF => self.contains(Self::RangeAppRegistered),
            0x10000.. => return false,
        } {
            return true;
        }

        match message_id {
            WM_KEYFIRST..=WM_KEYLAST => self.contains(Self::InputKeyboard),
            WM_MOUSEFIRST..=WM_MOUSELAST => self.contains(Self::InputMouse),
            WM_INPUT => self.contains(Self::InputRaw),

            WM_MOUSEACTIVATE | WM_ACTIVATEAPP | WM_ACTIVATE | WM_SETFOCUS | WM_KILLFOCUS
            | WM_ENABLE => self.contains(Self::WindowFocus),

            WM_SYSCOMMAND | WM_GETMINMAXINFO | WM_ENTERSIZEMOVE | WM_EXITSIZEMOVE
            | WM_WINDOWPOSCHANGING | WM_WINDOWPOSCHANGED | WM_SHOWWINDOW | WM_MOVING | WM_MOVE
            | WM_SIZING | WM_SIZE => self.contains(Self::WindowControl),

            WM_CLOSE => self.contains(Self::WindowClose),
            _ => false,
        }
    }
}
