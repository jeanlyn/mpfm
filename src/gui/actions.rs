use serde::Deserialize;

gpui_kit::actions!(
    mpfm,
    [
        AboutApp,
        CheckForUpdates,
        OpenSettings,
        ToggleCommandPalette,
        ToggleEditSessions,
        ToggleMountsPopover,
        UnmountAllMounts,
        QuitApp,
        ShowMainWindow,
        ToggleSidebar,
        ToggleCloseToMenuBar,
        NewConnection,
        ReloadConnections,
        ImportConnections,
        ExportConnections,
        UploadSingleFile,
        UploadBatchFiles,
        UploadFolder,
        CreateDirectory,
        RefreshFiles,
        NavigateBack,
        NavigateForward,
        NavigateUp,
        NavigateRoot,
        EditPath,
        PreviousTab,
        NextTab,
        CloseOverlay,
        FocusSearch,
        CopyCurrentPath,
        CloseActiveTab,
        CloseOtherTabs,
        CloseAllTabs,
        CancelActiveTransfer,
        ExportDiagnostics,
        CopyDiagnostics,
        OpenLogsFolder,
        SetLanguageZh,
        SetLanguageEn,
        SetThemeSystem,
        SetThemeLight,
        SetThemeDark,
        MinimizeWindow,
        ZoomWindow,
    ]
);

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct ActivateTabByIndex {
    pub index: usize,
}

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct OpenConnectionAction {
    pub connection_id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct FinishEditSessionAction {
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct ReopenEditSessionAction {
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct MountConnectionAction {
    pub connection_id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct UnmountConnectionAction {
    pub connection_id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct RevealMountAction {
    pub connection_id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct OpenMountOptionsAction {
    pub connection_id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct CopyMountPathAction {
    pub connection_id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct RefreshMountCacheAction {
    pub connection_id: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, gpui_kit::Action)]
#[action(namespace = mpfm, no_json)]
pub struct FlushMountAction {
    pub connection_id: String,
}
