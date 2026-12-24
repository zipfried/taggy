use gpui_kit::{App, KeyBinding, actions};

pub const GLOBAL_CONTEXT: &str = "TaggyApp";
pub const CONTEXT: &str = "TaggyWorkspace";
pub const MODAL_CONTEXT: &str = "TaggyModal";

actions!(
    taggy,
    [
        MoveUp,
        MoveDown,
        MoveLeft,
        MoveRight,
        ExtendUp,
        ExtendDown,
        MoveHome,
        MoveEnd,
        MovePageUp,
        MovePageDown,
        GoParentDir,
        SelectAll,
        OpenSelected,
        FocusSearch,
        OpenQuickTag,
        OpenCommandPalette,
        OpenQuickJump,
        ToggleSidebar,
        SetTagsSidebar,
        SetFoldersSidebar,
        TogglePreview,
        ToggleInspector,
        SetListView,
        SetGridView,
        ToggleSettings,
        RenameSelected,
        TrashSelected,
        CopySelectedPaths,
        CopyPlainPaths,
        RevealInFileManager,
        NewFolder,
        NewTag,
        RefreshReconcile,
        Undo,
        Redo,
        CloseModal,
        ModalTab,
        ModalTabPrev,
        GridZoomIn,
        GridZoomOut,
        GridZoomReset,
    ]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        // Global shortcuts (safe while inputs/modals are focused; focused inputs intercept their own Undo/Redo).
        KeyBinding::new("escape", CloseModal, Some(GLOBAL_CONTEXT)),
        KeyBinding::new("tab", ModalTab, Some(MODAL_CONTEXT)),
        KeyBinding::new("shift-tab", ModalTabPrev, Some(MODAL_CONTEXT)),
        KeyBinding::new("f5", RefreshReconcile, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", FocusSearch, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-f", FocusSearch, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-k", OpenCommandPalette, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-k", OpenCommandPalette, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-p", OpenQuickJump, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-p", OpenQuickJump, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-b", ToggleSidebar, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-b", ToggleSidebar, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-i", ToggleInspector, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-i", ToggleInspector, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-1", SetListView, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-1", SetListView, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-2", SetGridView, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-2", SetGridView, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-,", ToggleSettings, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-,", ToggleSettings, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-n", NewFolder, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-n", NewFolder, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-t", NewTag, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-t", NewTag, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-r", RefreshReconcile, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-r", RefreshReconcile, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-=", GridZoomIn, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-=", GridZoomIn, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd--", GridZoomOut, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl--", GridZoomOut, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-0", GridZoomReset, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-0", GridZoomReset, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-z", Undo, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-z", Undo, Some(GLOBAL_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-z", Redo, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-z", Redo, Some(GLOBAL_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-y", Redo, Some(GLOBAL_CONTEXT)),
        // Workspace-pane shortcuts (never fire while search, inline edit, or modal input is focused).
        KeyBinding::new("up", MoveUp, Some(CONTEXT)),
        KeyBinding::new("k", MoveUp, Some(CONTEXT)),
        KeyBinding::new("down", MoveDown, Some(CONTEXT)),
        KeyBinding::new("j", MoveDown, Some(CONTEXT)),
        KeyBinding::new("shift-up", ExtendUp, Some(CONTEXT)),
        KeyBinding::new("shift-k", ExtendUp, Some(CONTEXT)),
        KeyBinding::new("shift-down", ExtendDown, Some(CONTEXT)),
        KeyBinding::new("shift-j", ExtendDown, Some(CONTEXT)),
        KeyBinding::new("home", MoveHome, Some(CONTEXT)),
        KeyBinding::new("end", MoveEnd, Some(CONTEXT)),
        KeyBinding::new("pageup", MovePageUp, Some(CONTEXT)),
        KeyBinding::new("pagedown", MovePageDown, Some(CONTEXT)),
        KeyBinding::new("left", MoveLeft, Some(CONTEXT)),
        KeyBinding::new("h", MoveLeft, Some(CONTEXT)),
        KeyBinding::new("right", MoveRight, Some(CONTEXT)),
        KeyBinding::new("l", MoveRight, Some(CONTEXT)),
        KeyBinding::new("[", SetTagsSidebar, Some(CONTEXT)),
        KeyBinding::new("]", SetFoldersSidebar, Some(CONTEXT)),
        KeyBinding::new("i", ToggleInspector, Some(CONTEXT)),
        KeyBinding::new("backspace", GoParentDir, Some(CONTEXT)),
        KeyBinding::new("enter", OpenSelected, Some(CONTEXT)),
        KeyBinding::new("/", FocusSearch, Some(CONTEXT)),
        KeyBinding::new("t", OpenQuickTag, Some(CONTEXT)),
        KeyBinding::new("space", TogglePreview, Some(CONTEXT)),
        KeyBinding::new("f2", RenameSelected, Some(CONTEXT)),
        KeyBinding::new("delete", TrashSelected, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-backspace", TrashSelected, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-a", SelectAll, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-a", SelectAll, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", CopySelectedPaths, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", CopySelectedPaths, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-c", CopyPlainPaths, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-c", CopyPlainPaths, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-alt-r", RevealInFileManager, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-alt-r", RevealInFileManager, Some(CONTEXT)),
    ]);
}
