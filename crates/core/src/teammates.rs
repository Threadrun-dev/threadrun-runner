//! The teammate template library: 72 starting briefs across 12 industries, shared by the desktop app and the web
//! app. The JSON is the plain data the apps render; a teammate the agency saves is a loop plus the client and
//! template metadata in [`Teammate`].
use serde::Deserialize;
use std::sync::OnceLock;

/// One industry in the catalog, in the order the site and the apps show it.
#[derive(Debug, Clone, Deserialize)]
pub struct Industry {
    pub id: String,
    pub name: String,
    pub glyph: String,
    pub intro: String,
}

/// A starting brief. The agency adapts it for a client; it is not a running configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub industry: String,
    pub industry_id: String,
    pub glyph: String,
    pub tagline: String,
    pub brief: String,
    pub trigger: String,
    pub output: String,
    pub guardrail: String,
    pub tools: String,
    pub sell: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Catalog {
    pub industries: Vec<Industry>,
    pub templates: Vec<Template>,
}

const JSON: &str = include_str!("../data/teammates.json");

/// The one catalog, parsed once. The file is compiled in, so a broken catalog is a build-time test failure.
pub fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(JSON).expect("valid teammate catalog"))
}

/// The catalog as JSON, for clients that fetch it instead of linking the Rust crate (the web app).
pub fn json() -> &'static str {
    JSON
}

pub fn template(id: &str) -> Option<&'static Template> {
    catalog().templates.iter().find(|t| t.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_has_72_templates_in_12_industries() {
        let c = catalog();
        assert_eq!(c.industries.len(), 12);
        assert_eq!(c.templates.len(), 72);
        for t in &c.templates {
            assert!(!t.name.is_empty() && !t.brief.is_empty() && !t.output.is_empty());
            assert!(c.industries.iter().any(|i| i.id == t.industry_id), "{} has no industry", t.id);
        }
        for i in &c.industries {
            assert_eq!(c.templates.iter().filter(|t| t.industry_id == i.id).count(), 6, "{}", i.id);
        }
    }
}
