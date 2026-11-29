use serde::Deserialize;

gpui_kit::actions!(
    mpfm,
    [
        AboutApp,
        OpenSettings,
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
        NavigateUp,
        NavigateRoot,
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
