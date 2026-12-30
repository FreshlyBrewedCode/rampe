use gpui_kit::{AssetSource, Result, SharedString, assets::Assets as KitAssets};
use std::borrow::Cow;

gpui_kit::assets::icon_assets!(
    Extra,
    [
        Archive,
        ArrowDownToLine,
        CircleStop,
        Clock,
        Download,
        FolderOpen,
        FolderPlus,
        GitBranch,
        Hammer,
        MonitorOff,
        NotebookPen,
        PackageOpen,
        Pencil,
        Pin,
        PinOff,
        RefreshCw,
        RotateCcw,
        ScrollText,
        Settings2,
        ShieldX,
        Square,
        Trash
    ]
);

/// The icons the components draw, plus the few of ours that the default set lacks.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match Extra.load(path)? {
            Some(data) => Ok(Some(data)),
            None => KitAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = KitAssets.list(path)?;
        all.extend(Extra.list(path)?);
        Ok(all)
    }
}
