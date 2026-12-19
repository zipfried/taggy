use gpui_kit::{App, KeyBinding, actions};

pub const CONTEXT: &str = "TaggyWorkspace";

actions!(
    taggy,
    [
        MoveUp,
        MoveDown,
        OpenSelected,
        FocusSearch,
        OpenQuickTag,
        OpenCommandPalette,
        OpenQuickJump,
        ToggleSidebar,
        ToggleSidebarMode,
        TogglePreview,
        ToggleViewMode,
        RenameSelected,
        TrashSelected,
        CopySelectedPaths,
        NewFolder,
        NewTag,
        RefreshReconcile,
        CloseModal,
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", MoveUp, Some(CONTEXT)),
        KeyBinding::new("k", MoveUp, Some(CONTEXT)),
        KeyBinding::new("down", MoveDown, Some(CONTEXT)),
        KeyBinding::new("j", MoveDown, Some(CONTEXT)),
        KeyBinding::new("enter", OpenSelected, Some(CONTEXT)),
        KeyBinding::new("/", FocusSearch, Some(CONTEXT)),
        KeyBinding::new("t", OpenQuickTag, Some(CONTEXT)),
        KeyBinding::new("space", TogglePreview, Some(CONTEXT)),
        KeyBinding::new("f2", RenameSelected, Some(CONTEXT)),
        KeyBinding::new("delete", TrashSelected, Some(CONTEXT)),
        KeyBinding::new("backspace", TrashSelected, Some(CONTEXT)),
        KeyBinding::new("escape", CloseModal, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", FocusSearch, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-f", FocusSearch, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-k", OpenCommandPalette, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-k", OpenCommandPalette, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-p", OpenQuickJump, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-p", OpenQuickJump, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", CopySelectedPaths, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", CopySelectedPaths, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-b", ToggleSidebar, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-b", ToggleSidebar, Some(CONTEXT)),
    ]);
}
