//! Assets: GPUI Kit's component icons plus the Lucide icons the app uses. Add a name to
//! `AppIcons` when a screen needs an icon outside GPUI Kit's default set.

use std::borrow::Cow;

use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};

icon_assets!(
    AppIcons,
    [
        ArrowRightLeft,
        CircleCheck,
        CircleX,
        Construction,
        Copy,
        CopyPlus,
        Download,
        Ellipsis,
        FileInput,
        FilePen,
        FilePlus,
        FileQuestionMark,
        FolderInput,
        FolderKanban,
        FolderOpen,
        FolderPlus,
        Globe,
        House,
        KeyRound,
        LayoutDashboard,
        Link,
        ListChecks,
        ListX,
        Lock,
        Loader,
        LockOpen,
        Pencil,
        Play,
        Plug,
        PlugZap,
        Plus,
        RefreshCw,
        RotateCcw,
        RotateCcwClock,
        Save,
        Send,
        Server,
        Square,
        SquareChevronRight,
        SquareTerminal,
        SunMoon,
        Trash,
        TriangleAlert,
        Unplug,
        Upload,
        Variable,
        X,
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match AppIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = Assets.list(path)?;
        all.extend(AppIcons.list(path)?);
        Ok(all)
    }
}
