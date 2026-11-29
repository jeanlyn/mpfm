#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    Zh,
    En,
}

impl Lang {
    pub fn from_code(code: &str) -> Self {
        if code.eq_ignore_ascii_case("en") || code.to_ascii_lowercase().starts_with("en-") {
            Self::En
        } else {
            Self::Zh
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::En => "en",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Strings(pub Lang);

impl Strings {
    pub fn pick<'a>(&self, zh: &'a str, en: &'a str) -> &'a str {
        match self.0 {
            Lang::Zh => zh,
            Lang::En => en,
        }
    }

    pub fn app_title(&self) -> &'static str {
        self.pick(
            "多协议文件管理器 (MPFM)",
            "Multi-Protocol File Manager (MPFM)",
        )
    }

    pub fn connections(&self) -> &'static str {
        self.pick("连接管理", "Connections")
    }

    pub fn add_connection(&self) -> &'static str {
        self.pick("添加连接", "Add Connection")
    }

    pub fn edit_connection(&self) -> &'static str {
        self.pick("编辑连接", "Edit Connection")
    }

    pub fn copy_connection(&self) -> &'static str {
        self.pick("复制连接", "Copy Connection")
    }

    pub fn share_connection(&self) -> &'static str {
        self.pick("分享连接", "Share Connection")
    }

    pub fn delete_connection(&self) -> &'static str {
        self.pick("删除连接", "Delete Connection")
    }

    pub fn import_connections(&self) -> &'static str {
        self.pick("导入连接", "Import Connections")
    }

    pub fn export_all_connections(&self) -> &'static str {
        self.pick("导出全部连接", "Export All Connections")
    }

    pub fn reload_connections(&self) -> &'static str {
        self.pick("重新加载连接", "Reload Connections")
    }

    pub fn default_group_name(&self) -> &'static str {
        self.pick("全部连接", "All Connections")
    }

    pub fn add_group(&self) -> &'static str {
        self.pick("新建分组", "New Group")
    }

    pub fn edit_group(&self) -> &'static str {
        self.pick("编辑分组", "Edit Group")
    }

    pub fn delete_group(&self) -> &'static str {
        self.pick("删除分组", "Delete Group")
    }

    pub fn group_name(&self) -> &'static str {
        self.pick("分组名称", "Group Name")
    }

    pub fn upload_file(&self) -> &'static str {
        self.pick("上传文件", "Upload File")
    }

    pub fn batch_upload(&self) -> &'static str {
        self.pick("批量上传", "Batch Upload")
    }

    pub fn upload_folder(&self) -> &'static str {
        self.pick("上传文件夹", "Upload Folder")
    }

    pub fn create_folder(&self) -> &'static str {
        self.pick("新建文件夹", "New Folder")
    }

    pub fn refresh(&self) -> &'static str {
        self.pick("刷新", "Refresh")
    }

    pub fn parent_dir(&self) -> &'static str {
        self.pick("上一级", "Up")
    }

    pub fn root_dir(&self) -> &'static str {
        self.pick("根目录", "Root")
    }

    pub fn search_placeholder(&self) -> &'static str {
        self.pick("搜索当前目录文件...", "Search in current directory...")
    }

    pub fn name(&self) -> &'static str {
        self.pick("名称", "Name")
    }

    pub fn size(&self) -> &'static str {
        self.pick("大小", "Size")
    }

    pub fn modified(&self) -> &'static str {
        self.pick("修改时间", "Modified")
    }

    pub fn actions(&self) -> &'static str {
        self.pick("操作", "Actions")
    }

    pub fn edit(&self) -> &'static str {
        self.pick("编辑", "Edit")
    }

    pub fn finish_edit(&self) -> &'static str {
        self.pick("完成编辑", "Finish Edit")
    }

    pub fn reopen_edit(&self) -> &'static str {
        self.pick("重新打开", "Reopen")
    }

    pub fn abandon_edit(&self) -> &'static str {
        self.pick("放弃编辑", "Abandon Edit")
    }

    pub fn preview(&self) -> &'static str {
        self.pick("预览", "Preview")
    }

    pub fn download(&self) -> &'static str {
        self.pick("下载", "Download")
    }

    pub fn batch_download(&self) -> &'static str {
        self.pick("批量下载 (ZIP)", "Batch Download (ZIP)")
    }

    pub fn delete(&self) -> &'static str {
        self.pick("删除", "Delete")
    }

    pub fn cancel(&self) -> &'static str {
        self.pick("取消", "Cancel")
    }

    pub fn confirm(&self) -> &'static str {
        self.pick("确定", "Confirm")
    }

    pub fn save(&self) -> &'static str {
        self.pick("保存", "Save")
    }

    pub fn close(&self) -> &'static str {
        self.pick("关闭", "Close")
    }

    pub fn settings(&self) -> &'static str {
        self.pick("设置", "Settings")
    }

    pub fn language(&self) -> &'static str {
        self.pick("语言", "Language")
    }

    pub fn theme(&self) -> &'static str {
        self.pick("外观主题", "Appearance")
    }

    pub fn theme_system(&self) -> &'static str {
        self.pick("跟随系统", "System")
    }

    pub fn theme_light(&self) -> &'static str {
        self.pick("浅色", "Light")
    }

    pub fn theme_dark(&self) -> &'static str {
        self.pick("深色", "Dark")
    }

    pub fn local_editors(&self) -> &'static str {
        self.pick("本地编辑器", "Local Editors")
    }

    pub fn add_editor(&self) -> &'static str {
        self.pick("添加编辑器", "Add Editor")
    }

    pub fn choose_editor_from_disk(&self) -> &'static str {
        self.pick("从本机选择应用...", "Choose from Computer...")
    }

    pub fn diagnostics(&self) -> &'static str {
        self.pick("诊断与日志", "Diagnostics & Logs")
    }

    pub fn export_diagnostics(&self) -> &'static str {
        self.pick("导出诊断报告", "Export Diagnostics")
    }

    pub fn copy_diagnostics(&self) -> &'static str {
        self.pick("复制诊断报告", "Copy Diagnostics")
    }

    pub fn open_logs_folder(&self) -> &'static str {
        self.pick("打开日志目录", "Reveal Logs Folder")
    }

    pub fn menu_bar_settings(&self) -> &'static str {
        self.pick("菜单栏设置", "Menu Bar")
    }

    pub fn close_to_menu_bar(&self) -> &'static str {
        self.pick(
            "关闭主窗口时驻留菜单栏",
            "Keep running in menu bar when closing window",
        )
    }

    pub fn empty_dir(&self) -> &'static str {
        self.pick("当前目录为空", "This directory is empty")
    }

    pub fn welcome_title(&self) -> &'static str {
        self.pick("欢迎使用多协议文件管理器", "Welcome to MPFM")
    }

    pub fn welcome_subtitle(&self) -> &'static str {
        self.pick(
            "从左侧选择一个存储连接开始浏览，或点击下方按钮新建连接。支持 S3 / 本地文件系统 / FTP。",
            "Select a connection from the sidebar to start browsing, or create a new one. Supports S3, Local Filesystem, and FTP.",
        )
    }

    pub fn copy_cli_bash(&self) -> &'static str {
        self.pick("复制 Bash 下载命令", "Copy Bash Command")
    }

    pub fn copy_cli_powershell(&self) -> &'static str {
        self.pick("复制 PowerShell 下载命令", "Copy PowerShell Command")
    }

    pub fn copy_curl(&self) -> &'static str {
        self.pick("复制 curl 下载命令", "Copy curl Command")
    }

    pub fn copy_to_connection(&self) -> &'static str {
        self.pick("复制到其他连接", "Copy to Connection")
    }
}
