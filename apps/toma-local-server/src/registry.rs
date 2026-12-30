//! A host-owned snapshot. Template paths never come from credentials or requests.
use cap_std::{ambient_authority, fs::Dir};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, Read},
    path::Path,
    sync::Arc,
    time::Duration,
};
use toma::{Agent, AgentTemplate, InstanceLimits, InstancePool, Runtime, Scope, TemplateId};
use toma_server::Server;

pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_FILE: usize = 65_536;
const MAX_TEMPLATES: usize = 16;
const MAX_GRANTS: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    templates: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    alias: String,
    name: String,
    version: String,
    file: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SingleGrant {
    tenant: String,
    subject: String,
    session: String,
    alias: String,
    version: String,
    bearer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grants {
    grants: Vec<Grant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    tenant: String,
    subject: String,
    session: String,
    aliases: Vec<String>,
    bearer: String,
}

pub(crate) enum Source {
    Single(Box<Agent>),
    Registry(HashMap<String, Export>),
}

pub(crate) struct Export {
    owners: HashSet<Scope>,
    id: TemplateId,
    agent: Agent,
}

pub(crate) struct Registry {
    templates: HashMap<String, Export>,
    users: HashMap<String, Scope>,
}

fn read_file(file: File) -> Result<String> {
    if !file.metadata()?.is_file() {
        return Err("regular file required".into());
    }
    let mut text = String::new();
    file.take((MAX_FILE + 1) as u64).read_to_string(&mut text)?;
    if text.len() > MAX_FILE {
        return Err("template too large".into());
    }
    Ok(text)
}

fn template(file: File) -> Result<Agent> {
    let agent = Agent::from_toml(&read_file(file)?)?;
    let def = agent.definition();
    if def.model != "default"
        || def.output.is_some()
        || def.token_budget.is_some()
        || def.run_budget.is_some()
        || !def.tools.is_empty()
        || !def.isolated_tools.is_empty()
        || !def.write_tools.is_empty()
        || !def.skills.is_empty()
        || !def.available_skills.is_empty()
        || !def.explicit_skills.is_empty()
        || !def.skill_resources.is_empty()
    {
        return Err("unsupported local capability".into());
    }
    Ok(agent)
}

impl Source {
    pub fn single(path: &Path) -> Result<Self> {
        Ok(Self::Single(Box::new(template(File::open(path)?)?)))
    }

    pub fn registry(path: &Path) -> Result<Self> {
        let manifest: Manifest = toml::from_str(&read_file(File::open(path)?)?)?;
        if !(1..=MAX_TEMPLATES).contains(&manifest.templates.len()) {
            return Err("invalid template count".into());
        }
        let root = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let dir = Dir::open_ambient_dir(root, ambient_authority())?;
        let mut templates = HashMap::new();
        let mut ids = HashSet::new();
        for entry in manifest.templates {
            let id = TemplateId::new(&entry.name, &entry.version)?;
            if templates.contains_key(&entry.alias) || !ids.insert(id.clone()) {
                return Err("duplicate export or template".into());
            }
            if !dir.metadata(&entry.file)?.is_file() {
                return Err("regular template file required".into());
            }
            let agent = template(dir.open(&entry.file)?.into_std())?;
            if agent.definition().name != id.name {
                return Err("unexpected template name".into());
            }
            templates.insert(
                entry.alias,
                Export {
                    owners: HashSet::new(),
                    id,
                    agent,
                },
            );
        }
        Ok(Self::Registry(templates))
    }

    pub fn authorize(self, input: impl BufRead) -> Result<Registry> {
        let limit = match &self {
            Self::Single(_) => 4096,
            Self::Registry(_) => MAX_FILE,
        };
        let mut line = Vec::new();
        input
            .take((limit + 1) as u64)
            .read_until(b'\n', &mut line)?;
        if line.len() > limit || !line.ends_with(b"\n") {
            return Err("invalid grant framing".into());
        }
        let (mut templates, grants) = match self {
            Self::Single(agent) => {
                let single: SingleGrant = serde_json::from_slice(&line)?;
                let id = TemplateId::new(&agent.definition().name, &single.version)?;
                let export = Export {
                    owners: HashSet::new(),
                    id,
                    agent: *agent,
                };
                let grant = Grant {
                    tenant: single.tenant,
                    subject: single.subject,
                    session: single.session,
                    aliases: vec![single.alias.clone()],
                    bearer: single.bearer,
                };
                (HashMap::from([(single.alias, export)]), vec![grant])
            }
            Self::Registry(templates) => {
                (templates, serde_json::from_slice::<Grants>(&line)?.grants)
            }
        };
        if !(1..=MAX_GRANTS).contains(&grants.len()) {
            return Err("invalid grant count".into());
        }
        let mut users = HashMap::new();
        let mut scopes = HashSet::new();
        for grant in grants {
            let scope = Scope::new(&grant.tenant, &grant.subject, &grant.session)?;
            // Authorization after authentication is keyed by the entire Scope.
            // Never union permissions from two credentials resolving to one Scope.
            if grant.bearer.len() != 64
                || !grant.bearer.bytes().all(|c| c.is_ascii_hexdigit())
                || !scopes.insert(scope.clone())
                || users.insert(grant.bearer, scope.clone()).is_some()
                || grant.aliases.is_empty()
            {
                return Err("invalid or ambiguous grant".into());
            }
            for alias in grant.aliases {
                if !templates
                    .get_mut(&alias)
                    .ok_or("unknown export")?
                    .owners
                    .insert(scope.clone())
                {
                    return Err("duplicate alias in grant".into());
                }
            }
        }
        Ok(Registry { templates, users })
    }
}

pub(crate) struct Access {
    users: HashMap<String, Scope>,
    rules: HashMap<String, (TemplateId, Arc<HashSet<Scope>>)>,
}

impl Registry {
    // A caller can paste a grant into an otherwise ordinary message.
    pub fn mask_grants(&self, mut rt: Runtime) -> Result<Runtime> {
        for bearer in self.users.keys() {
            rt = rt.redact_log_secret(bearer)?;
        }
        Ok(rt)
    }

    pub fn install(self, rt: &Runtime) -> Result<(InstancePool<'_>, Access)> {
        // One root per request. Runtime still enforces each definition's own step limit.
        let tree_steps = self
            .templates
            .values()
            .map(|t| t.agent.definition().max_steps)
            .max()
            .ok_or("empty registry")?;
        let mut pool = InstancePool::new(
            rt,
            InstanceLimits {
                max_live_per_tenant: 4,
                max_depth: 0,
                max_pairs: 1,
                tree_steps,
                lifetime: Duration::from_secs(30),
            },
        )?;
        let mut rules = HashMap::new();
        for (alias, export) in self.templates {
            let owners = Arc::new(export.owners);
            let allowed = owners.clone();
            pool = pool.register(AgentTemplate::new(
                export.agent,
                &export.id.version,
                move |scope, parent| parent.is_none() && allowed.contains(scope),
            )?)?;
            rules.insert(alias, (export.id, owners));
        }
        Ok((
            pool,
            Access {
                users: self.users,
                rules,
            },
        ))
    }
}

impl Access {
    pub fn mount<'a>(self, pool: &'a InstancePool<'a>) -> Result<Server<'a>> {
        let rules = Arc::new(self.rules);
        let auth = rules.clone();
        let mut server = Server::new(
            pool,
            4,
            move |token| self.users.get(token).cloned(),
            move |scope, alias, id| {
                auth.get(alias)
                    .is_some_and(|(pin, owners)| pin == id && owners.contains(scope))
            },
        )?;
        for (alias, (pin, _)) in rules.iter() {
            server = server.export(alias, pin.clone())?;
        }
        Ok(server)
    }
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
