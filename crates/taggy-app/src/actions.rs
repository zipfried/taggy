use gpui_kit::{App, KeyBinding, actions};

pub const GLOBAL_CONTEXT: &str = "TaggyApp";
pub const CONTEXT: &str = "TaggyWorkspace";
pub const MODAL_CONTEXT: &str = "TaggyModal";
const GLOBAL_NON_INPUT_CONTEXT: &str = "TaggyApp && !Input";
const WORKSPACE_NON_INPUT_CONTEXT: &str = "TaggyWorkspace && !Input";

actions!(
    taggy,
    [
        MoveUp,
        MoveDown,
        MoveLeft,
        MoveRight,
        ExtendUp,
        ExtendDown,
        ExtendLeft,
        ExtendRight,
        MoveHome,
        MoveEnd,
        MovePageUp,
        MovePageDown,
        GoParentDir,
        NavBack,
        NavForward,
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
        KeyBinding::new("cmd-z", Undo, Some(GLOBAL_NON_INPUT_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-z", Undo, Some(GLOBAL_NON_INPUT_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-z", Redo, Some(GLOBAL_NON_INPUT_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-z", Redo, Some(GLOBAL_NON_INPUT_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-y", Redo, Some(GLOBAL_NON_INPUT_CONTEXT)),
        // Workspace-pane shortcuts (never fire while search, inline edit, or modal input is focused).
        KeyBinding::new("up", MoveUp, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("k", MoveUp, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("down", MoveDown, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("j", MoveDown, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("shift-up", ExtendUp, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("shift-k", ExtendUp, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("shift-down", ExtendDown, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("shift-j", ExtendDown, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("shift-left", ExtendLeft, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("shift-h", ExtendLeft, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new(
            "shift-right",
            ExtendRight,
            Some(WORKSPACE_NON_INPUT_CONTEXT),
        ),
        KeyBinding::new("shift-l", ExtendRight, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("alt-left", NavBack, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("alt-right", NavForward, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-[", NavBack, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-]", NavForward, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("home", MoveHome, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("end", MoveEnd, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("pageup", MovePageUp, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("pagedown", MovePageDown, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("left", MoveLeft, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("h", MoveLeft, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("right", MoveRight, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("l", MoveRight, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("[", SetTagsSidebar, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("]", SetFoldersSidebar, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("i", ToggleInspector, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("backspace", GoParentDir, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("enter", OpenSelected, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("/", FocusSearch, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("t", OpenQuickTag, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("space", TogglePreview, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("f2", RenameSelected, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        KeyBinding::new("delete", TrashSelected, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "cmd-backspace",
            TrashSelected,
            Some(WORKSPACE_NON_INPUT_CONTEXT),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-a", SelectAll, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-a", SelectAll, Some(WORKSPACE_NON_INPUT_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "cmd-c",
            CopySelectedPaths,
            Some(WORKSPACE_NON_INPUT_CONTEXT),
        ),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-c",
            CopySelectedPaths,
            Some(WORKSPACE_NON_INPUT_CONTEXT),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "cmd-shift-c",
            CopyPlainPaths,
            Some(WORKSPACE_NON_INPUT_CONTEXT),
        ),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-shift-c",
            CopyPlainPaths,
            Some(WORKSPACE_NON_INPUT_CONTEXT),
        ),
        #[cfg(target_os = "macos")]
        KeyBinding::new(
            "cmd-alt-r",
            RevealInFileManager,
            Some(WORKSPACE_NON_INPUT_CONTEXT),
        ),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new(
            "ctrl-alt-r",
            RevealInFileManager,
            Some(WORKSPACE_NON_INPUT_CONTEXT),
        ),
    ]);
}
