use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub title: String,
    pub slug: String,
    pub body: String,
    pub summary: String,
    pub series: String,
    pub tags: String,
    pub date: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub name: String,
    pub school: String,
    pub role: String,
    pub introduction: String,
    pub avatar: String,
    pub github: String,
    pub email: String,
    pub internship: Internship,
    pub job_status: JobStatus,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Internship {
    pub company: String,
    pub position: String,
    pub period: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct JobStatus {
    pub visible: bool,
    pub text: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    #[serde(default)]
    pub slug: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    pub title: String,
    #[serde(default)]
    pub eyebrow: String,
    pub description: String,
    pub highlights: Vec<String>,
    pub tags: Vec<String>,
    #[serde(default)]
    pub featured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<String>>,
}

// 数组保留站长设置的顺序。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Site {
    pub profile: Profile,
    pub projects: Vec<Project>,
    pub featured: Vec<String>,
    #[serde(default)]
    pub stack_groups: Vec<StackGroup>,
    #[serde(default)]
    pub timeline: Vec<TimelineItem>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineItem {
    pub period: String,
    pub title: String,
    pub subtitle: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct StackGroup {
    pub title: String,
    pub items: Vec<String>,
}

impl Site {
    // 只在升级和恢复时补齐旧数据，绝不在读取时分配标识。
    pub fn ensure_project_slugs(&mut self) -> anyhow::Result<()> {
        let mut used = HashSet::new();
        for p in &self.projects {
            if !p.slug.is_empty() {
                anyhow::ensure!(
                    crate::admin::slug_ok(&p.slug) && used.insert(p.slug.clone()),
                    "项目标识无效或重复"
                );
            }
        }
        for p in &mut self.projects {
            if p.slug.is_empty() {
                p.slug = new_project_slug(&used);
                used.insert(p.slug.clone());
            }
        }
        Ok(())
    }
}

pub fn new_project_slug(used: &HashSet<String>) -> String {
    loop {
        let slug = format!("project-{}", Uuid::new_v4().simple());
        if !used.contains(&slug) {
            return slug;
        }
    }
}
