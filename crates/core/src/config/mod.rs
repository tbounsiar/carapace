pub mod app_settings;
mod home;
pub mod jump;
mod migrate;
pub mod model;
mod settings;
mod store;
pub mod validate;

pub use home::resolve_home;
#[cfg(any(test, feature = "test-support"))]
pub use migrate::LegacyEnvironment;
pub use migrate::{LegacyProject, MigrationPlan};
pub use model::{
    AnalyticsSettings, Category, CategoryChoice, CategoryChoices, Collection, CommandInput,
    ConfigFile, Consent, EditorMode, Environment, EnvironmentKind, ExternalEditor, Host, HostInput,
    KeyAlgorithm, KeyEntry, KeyOrigin, Node, Project, SavedCommand, Tunnel, TunnelInput, Variable,
    VariableKind, VariableScope,
};
#[cfg(test)]
pub use settings::UpdateSettings;
pub use settings::{
    DEFAULT_FONT_SIZE, FONT_SIZE_MAX, FONT_SIZE_MIN, HistoryMode, KeyType, Language, Palette,
    Settings, SettingsPatch, SidebarFilter, ThemeMode, accent_color, check_key_folder,
    is_font_size,
};
pub(crate) use store::{AddedHosts, Names, NewHost, NewHosts, NewJump, clean_commands, same_path};
pub use store::{
    ConfigError, ConfigStore, Held, KeychainMigration, Moved, Removed, Revision, TreeNode,
    peek_settings,
};
pub use validate::is_local_absolute;
