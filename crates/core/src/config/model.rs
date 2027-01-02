use serde::{Deserialize, Deserializer, Serialize};

/// A `${name}` template; see the `vars` module.
pub type Template = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum VariableKind {
    Plain,
    Secret,
}

/// `value` is the plain value; it is always `None` for a secret, whose value lives in the keychain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Variable {
    pub name: String,
    pub kind: VariableKind,
    #[serde(default)]
    pub value: Option<String>,
}

/// Secret fields are `None` (ask or use a saved connection secret) or a single `${name}` reference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AuthMethod {
    Password {
        #[serde(default)]
        password: Option<Template>,
    },
    #[serde(rename_all = "camelCase")]
    Key {
        key_path: Template,
        #[serde(default)]
        passphrase: Option<Template>,
    },
    Agent,
}

/// `project_id: None` is Home; `parent_id: None` is the root of the scope, otherwise a
/// collection of the same scope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub id: String,
    pub name: String,
    pub project_id: Option<String>,
    pub parent_id: Option<String>,
    pub hostname: Template,
    pub port: Template,
    pub username: Template,
    pub auth: AuthMethod,
    /// The host of the same scope this one is reached through; `None` connects directly. May
    /// name a host that is gone: connecting is refused then, never direct (see `config::jump`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host_id: Option<String>,
    /// Saved local port forwards. Absent in files written before tunnels existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tunnels: Vec<Tunnel>,
}

/// A local port forward: `127.0.0.1:local_port` on this computer to `remote_host:remote_port`
/// as seen from the SSH server. The bind address is fixed on purpose. `id` is unique within
/// its host only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tunnel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub local_port: u16,
    pub remote_host: Template,
    pub remote_port: Template,
    #[serde(default)]
    pub start_at_connect: bool,
}

/// A tunnel as edited: `id` keeps a saved tunnel's id, `None` makes a new one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    pub local_port: u16,
    pub remote_host: Template,
    pub remote_port: Template,
    #[serde(default)]
    pub start_at_connect: bool,
}

impl From<&Tunnel> for TunnelInput {
    fn from(t: &Tunnel) -> Self {
        Self {
            id: Some(t.id.clone()),
            label: t.label.clone(),
            local_port: t.local_port,
            remote_host: t.remote_host.clone(),
            remote_port: t.remote_port.clone(),
            start_at_connect: t.start_at_connect,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub id: String,
    pub name: String,
    pub project_id: Option<String>,
    pub parent_id: Option<String>,
}

/// A key/value row of a request (query parameter, header, form field). Both are templates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub name: Template,
    pub value: Template,
    pub enabled: bool,
}

/// Only text parts exist for now; the tag leaves room for file parts without a migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PartKind {
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub kind: PartKind,
    pub name: Template,
    pub value: Template,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RequestBody {
    None,
    Raw {
        text: Template,
        content_type: Template,
    },
    Json {
        text: Template,
    },
    Form {
        fields: Vec<Row>,
    },
    Multipart {
        parts: Vec<Part>,
    },
}

/// Secret fields are `None` or a single `${name}` reference to a secret variable, as for hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RequestAuth {
    None,
    Basic {
        username: Template,
        #[serde(default)]
        password: Option<Template>,
    },
    Bearer {
        #[serde(default)]
        token: Option<Template>,
    },
    /// Builds before this kind existed refuse the file that holds one (see `store::serialize`).
    ApiKey {
        place: ApiKeyPlace,
        name: Template,
        #[serde(default)]
        value: Option<Template>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApiKeyPlace {
    Header,
    Query,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestSettings {
    pub follow_redirects: bool,
    pub timeout_secs: u32,
}

impl Default for RequestSettings {
    fn default() -> Self {
        Self {
            follow_redirects: true,
            timeout_secs: 30,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HttpMethod {
    #[default]
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
}

impl HttpMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
        }
    }
}

/// What a request sends. The URL holds no enabled query row: they are appended, encoded, at
/// send. Never holds a secret value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestDefinition {
    pub method: HttpMethod,
    pub url: Template,
    #[serde(default)]
    pub query: Vec<Row>,
    #[serde(default)]
    pub headers: Vec<Row>,
    pub body: RequestBody,
    pub auth: RequestAuth,
    #[serde(default)]
    pub settings: RequestSettings,
    /// A host of the request's scope whose SSH connection carries the request; `None` sends
    /// it from this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_host_id: Option<String>,
}

impl Default for RequestDefinition {
    fn default() -> Self {
        Self {
            method: HttpMethod::Get,
            url: String::new(),
            query: Vec::new(),
            headers: Vec::new(),
            body: RequestBody::None,
            auth: RequestAuth::None,
            settings: RequestSettings::default(),
            via_host_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    pub id: String,
    pub name: String,
    pub project_id: Option<String>,
    pub parent_id: Option<String>,
    #[serde(flatten)]
    pub definition: RequestDefinition,
}

/// A shell command kept as text, `{{name}}` being a variable (see `commands`). Not run by the
/// app: a terminal gets it on the user's demand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedCommand {
    pub id: String,
    pub name: String,
    pub project_id: Option<String>,
    pub parent_id: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A command as edited; the save cleans its three texts. An empty description is none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandInput {
    pub name: String,
    pub text: String,
    pub description: Option<String>,
}

/// Entry of the flat node list; the tree is given by `parent_id`. Only collections hold nodes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Node {
    Collection(Collection),
    Host(Host),
    Request(Request),
    Command(SavedCommand),
}

impl Node {
    pub fn id(&self) -> &str {
        match self {
            Node::Collection(c) => &c.id,
            Node::Host(h) => &h.id,
            Node::Request(r) => &r.id,
            Node::Command(c) => &c.id,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Node::Collection(c) => &c.name,
            Node::Host(h) => &h.name,
            Node::Request(r) => &r.name,
            Node::Command(c) => &c.name,
        }
    }

    pub fn project_id(&self) -> Option<&str> {
        match self {
            Node::Collection(c) => c.project_id.as_deref(),
            Node::Host(h) => h.project_id.as_deref(),
            Node::Request(r) => r.project_id.as_deref(),
            Node::Command(c) => c.project_id.as_deref(),
        }
    }

    pub fn parent_id(&self) -> Option<&str> {
        match self {
            Node::Collection(c) => c.parent_id.as_deref(),
            Node::Host(h) => h.parent_id.as_deref(),
            Node::Request(r) => r.parent_id.as_deref(),
            Node::Command(c) => c.parent_id.as_deref(),
        }
    }

    pub fn set_location(&mut self, project_id: Option<String>, parent_id: Option<String>) {
        let (p, q) = match self {
            Node::Collection(c) => (&mut c.project_id, &mut c.parent_id),
            Node::Host(h) => (&mut h.project_id, &mut h.parent_id),
            Node::Request(r) => (&mut r.project_id, &mut r.parent_id),
            Node::Command(c) => (&mut c.project_id, &mut c.parent_id),
        };
        *p = project_id;
        *q = parent_id;
    }

    pub fn set_id(&mut self, id: String) {
        match self {
            Node::Collection(c) => c.id = id,
            Node::Host(h) => h.id = id,
            Node::Request(r) => r.id = id,
            Node::Command(c) => c.id = id,
        }
    }

    pub fn set_name(&mut self, name: String) {
        match self {
            Node::Collection(c) => c.name = name,
            Node::Host(h) => h.name = name,
            Node::Request(r) => r.name = name,
            Node::Command(c) => c.name = name,
        }
    }

    pub fn as_host(&self) -> Option<&Host> {
        match self {
            Node::Host(h) => Some(h),
            _ => None,
        }
    }

    pub fn as_request(&self) -> Option<&Request> {
        match self {
            Node::Request(r) => Some(r),
            _ => None,
        }
    }

    pub fn as_command(&self) -> Option<&SavedCommand> {
        match self {
            Node::Command(c) => Some(c),
            _ => None,
        }
    }

    pub fn is_collection(&self) -> bool {
        matches!(self, Node::Collection(_))
    }

    /// Siblings of the same kind share a name space; other kinds never collide.
    pub fn same_kind(&self, other: &Node) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostInput {
    pub name: String,
    pub hostname: Template,
    #[serde(deserialize_with = "port_template")]
    pub port: Template,
    pub username: Template,
    pub auth: AuthMethod,
    #[serde(default)]
    pub jump_host_id: Option<String>,
}

/// Accepts a number too, so a literal port typed as a number is not a deserialization error.
fn port_template<'de, D: Deserializer<'de>>(d: D) -> Result<Template, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Port {
        Text(String),
        Number(i64),
    }
    Ok(match Port::deserialize(d)? {
        Port::Text(s) => s,
        Port::Number(n) => n.to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub variables: Vec<Variable>,
    #[serde(default)]
    pub environments: Vec<Environment>,
    /// One of `environments`, or `None` for "no environment".
    #[serde(default)]
    pub active_environment_id: Option<String>,
}

impl Project {
    pub fn new(id: String, name: String, variables: Vec<Variable>) -> Self {
        Self {
            id,
            name,
            variables,
            environments: Vec::new(),
            active_environment_id: None,
        }
    }

    pub fn environment(&self, id: &str) -> Option<&Environment> {
        self.environments.iter().find(|e| e.id == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EnvironmentKind {
    Production,
    Staging,
    Development,
    Other,
}

/// A named set of values over the project's variables; it wins over the project layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Environment {
    pub id: String,
    pub name: String,
    pub kind: EnvironmentKind,
    #[serde(default)]
    pub variables: Vec<Variable>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFile {
    pub version: u32,
    #[serde(default)]
    pub variables: Vec<Variable>,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub keys: Vec<KeyEntry>,
}

/// How remote files are opened outside the app. `appPath` is kept while `mode` is `system` so
/// switching back restores it; it is only used with `custom`. Missing or malformed means the
/// system default with the notice still shown.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalEditor {
    pub mode: EditorMode,
    #[serde(default)]
    pub app_path: Option<String>,
    #[serde(default)]
    pub notice_seen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EditorMode {
    #[default]
    System,
    Custom,
}

/// Usage analytics choices, one per category, kept in `settings.toml`. Missing, or written by a
/// hand edit in a shape we do not know, means unset: a bad value must never turn a category on,
/// nor make the whole file corrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsSettings {
    pub categories: CategoryChoices,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Launch,
    Features,
    Connections,
    Crashes,
}

impl Category {
    pub const COUNT: usize = 4;
    pub const ALL: [Category; Self::COUNT] = [
        Category::Launch,
        Category::Features,
        Category::Connections,
        Category::Crashes,
    ];

    /// The key in `settings.toml` and on the IPC boundary.
    pub fn name(self) -> &'static str {
        match self {
            Category::Launch => "launch",
            Category::Features => "features",
            Category::Connections => "connections",
            Category::Crashes => "crashes",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// An unset category is not written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct CategoryChoices {
    #[serde(skip_serializing_if = "CategoryChoice::is_unset")]
    pub launch: CategoryChoice,
    #[serde(skip_serializing_if = "CategoryChoice::is_unset")]
    pub features: CategoryChoice,
    #[serde(skip_serializing_if = "CategoryChoice::is_unset")]
    pub connections: CategoryChoice,
    #[serde(skip_serializing_if = "CategoryChoice::is_unset")]
    pub crashes: CategoryChoice,
}

impl CategoryChoices {
    pub fn get(&self, category: Category) -> CategoryChoice {
        match category {
            Category::Launch => self.launch,
            Category::Features => self.features,
            Category::Connections => self.connections,
            Category::Crashes => self.crashes,
        }
    }

    pub fn set(&mut self, category: Category, choice: CategoryChoice) {
        match category {
            Category::Launch => self.launch = choice,
            Category::Features => self.features = choice,
            Category::Connections => self.connections = choice,
            Category::Crashes => self.crashes = choice,
        }
    }

    pub fn all(choice: CategoryChoice) -> Self {
        Self {
            launch: choice,
            features: choice,
            connections: choice,
            crashes: choice,
        }
    }
}

/// `version` is the catalogue version the answer was given for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CategoryChoice {
    pub consent: Consent,
    pub version: u32,
}

impl CategoryChoice {
    pub fn is_unset(&self) -> bool {
        self.consent == Consent::Unset
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Consent {
    #[default]
    Unset,
    Granted,
    Denied,
}

impl ConfigFile {
    pub fn project(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id() == id)
    }

    pub fn host(&self, id: &str) -> Option<&Host> {
        self.node(id).and_then(Node::as_host)
    }

    pub fn request(&self, id: &str) -> Option<&Request> {
        self.node(id).and_then(Node::as_request)
    }

    pub fn command(&self, id: &str) -> Option<&SavedCommand> {
        self.node(id).and_then(Node::as_command)
    }

    /// The node and every node below it, the node first.
    pub fn subtree(&self, id: &str) -> Vec<&Node> {
        let mut out: Vec<&Node> = self.node(id).into_iter().collect();
        let mut i = 0;
        // Bounded so a cycle in an unvalidated list cannot loop forever.
        while i < out.len() && out.len() <= self.nodes.len() {
            let node: &Node = out[i];
            if node.is_collection() {
                out.extend(
                    self.nodes
                        .iter()
                        .filter(|n| n.parent_id() == Some(node.id())),
                );
            }
            i += 1;
        }
        out
    }

    pub fn key(&self, id: &str) -> Option<&KeyEntry> {
        self.keys.iter().find(|k| k.id == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeyAlgorithm {
    Ed25519,
    Rsa,
}

/// Who created the key files. Only generated keys may have their files deleted. Entries
/// written before the field existed are fixed up on load (see `ConfigStore`); the default is the
/// safe one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeyOrigin {
    Generated,
    #[default]
    Imported,
}

/// A registered SSH key: public data and where the private key file is. `managed` keys live in
/// the app's keys directory; `origin` says whether the app generated the files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyEntry {
    pub id: String,
    pub name: String,
    pub path: String,
    pub managed: bool,
    #[serde(default)]
    pub origin: KeyOrigin,
    pub algorithm: KeyAlgorithm,
    pub bits: Option<u32>,
    pub public_key: String,
    pub fingerprint: String,
    pub comment: String,
    pub encrypted: bool,
}

impl Default for ConfigFile {
    fn default() -> Self {
        Self {
            version: super::store::VERSION,
            variables: Vec::new(),
            projects: Vec::new(),
            nodes: Vec::new(),
            keys: Vec::new(),
        }
    }
}

/// Where a list of variables lives.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum VariableScope {
    Global,
    Project {
        project_id: String,
    },
    Environment {
        project_id: String,
        environment_id: String,
    },
}
