//! 67 §6.5: an agent proposing a hire files a task with its manager; the
//! task is the approval. Pure: the actor asks the tasks plugin to create it.

use crate::types::AgentFile;

/// The `Hire agent …` task: title, the proposed file's facts, the charter,
/// and how to approve or refuse.
pub fn hire_task(file: &AgentFile, proposed_by: &str, manager: tasks::Owner) -> tasks::TaskCreate {
    let name = file.name.as_str();
    let envs_line = if file.environments.is_empty() {
        String::new()
    } else {
        format!("\n- environments: {}", file.environments.join(", "))
    };
    let mut brief = format!(
        "{proposed_by} proposes hiring **{}** (`{name}`).\n\n\
         - reports_to: {}\n- budget: {}\n- tools: {}\n- mcp: {}{envs_line}\n\n## Charter\n\n{}\n\n",
        file.title,
        file.reports_to,
        file.budget,
        file.tools.as_deref().unwrap_or("default"),
        match &file.mcp {
            None => "all".to_owned(),
            Some(l) if l.is_empty() => "none".to_owned(),
            Some(l) => l.join(", "),
        },
        file.body.trim(),
    );
    brief.push_str(&format!(
        "Approve with `agent_approve` (Agents view / RPC); refuse by deleting `agents/{name}.md`."
    ));
    tasks::TaskCreate {
        state: tasks::TaskState::Todo,
        title: format!("Hire agent {name} ({})", file.title),
        brief,
        owner: manager,
        reviewer: None,
        parent: None,
        project: None,
        where_: None,
        harness: None,
        external: vec![],
        done_when: None,
        attachments: vec![],
        priority: None,
        blockers: vec![],
        accent: None,
        why: None,
        item: None,
    }
}

/// The `Review knowledge …` task filed for an author's manager (or the owner)
/// when a shared `procedure` or `warning` lands in `status: proposed`.
pub fn knowledge_review_task(
    p: &knowledge::KnowledgeProposal,
    reviewer: tasks::Owner,
) -> tasks::TaskCreate {
    let lead = if p.reverted {
        format!(
            "{} edited approved {} **{}** (`{}`), reverting it to `proposed`.",
            p.by, p.type_, p.title, p.id
        )
    } else {
        format!(
            "{} proposes sharing {} **{}** (`{}`).",
            p.by, p.type_, p.title, p.id
        )
    };
    let mut brief = format!(
        "{lead}\n\n\
         - concept: `{}`\n\
         - type: {}\n\
         - owner: {}\n\
         - visibility: {}\n",
        p.id,
        p.type_,
        p.owner,
        p.visibility.as_str(),
    );
    if !p.description.trim().is_empty() && p.description.trim() != p.title.trim() {
        brief.push_str(&format!("- description: {}\n", p.description.trim()));
    }
    brief.push_str(&format!(
        "\nInspect with `knowledge_get(\"{id}\")`. \
         Approve with `knowledge_approve(\"{id}\")` (or Knowledge view / RPC) to make it live for \
         `<knowledge>` hints; to reject, ask {owner} to revise it or set visibility back to `private`.",
        id = p.id,
        owner = p.owner,
    ));
    tasks::TaskCreate {
        state: tasks::TaskState::Todo,
        title: format!("Review knowledge {}: {}", p.id, p.title),
        brief,
        owner: reviewer,
        reviewer: None,
        parent: None,
        project: None,
        where_: None,
        harness: None,
        external: vec![],
        done_when: Some(format!(
            "Read `{id}` with `knowledge_get(\"{id}\")` and either approve it with `knowledge_approve(\"{id}\")` or ask {owner} to revise or keep it private.",
            id = p.id,
            owner = p.owner,
        )),
        attachments: vec![],
        priority: None,
        blockers: vec![],
        accent: None,
        why: None,
        item: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file;

    #[test]
    fn hire_task_names_the_agent_the_charter_and_the_approval() {
        let f = file::parse(
            "ops",
            "---\ntitle: Ops\nreports_to: cto\nbudget: 40 USD/month\ntools: mutating\nmcp: [grafana]\n---\nYou run prod.\n",
        )
        .unwrap();
        let t = hire_task(&f, "agent:cto", tasks::Owner::Agent("cto".into()));
        assert_eq!(t.title, "Hire agent ops (Ops)");
        assert_eq!(t.owner, tasks::Owner::Agent("cto".into()));
        assert!(
            t.brief
                .starts_with("agent:cto proposes hiring **Ops** (`ops`).")
        );
        assert!(t.brief.contains(
            "- reports_to: cto\n- budget: 40 USD/month\n- tools: mutating\n- mcp: grafana\n"
        ));
        assert!(t.brief.contains("## Charter\n\nYou run prod.\n"));
        assert!(t.brief.ends_with(
            "Approve with `agent_approve` (Agents view / RPC); refuse by deleting `agents/ops.md`."
        ));
    }

    #[test]
    fn knowledge_review_task_formats_proposal_and_reverted_edit() {
        let p = knowledge::KnowledgeProposal {
            id: "procedures/deploy".into(),
            type_: "procedure".into(),
            title: "Deploy safely".into(),
            description: "Canary rollout".into(),
            owner: "agent:ops".into(),
            visibility: knowledge::Visibility::Shared,
            by: "agent:ops".into(),
            manager: Some("agent:cto".into()),
            reverted: false,
        };
        let t = knowledge_review_task(&p, tasks::Owner::Agent("cto".into()));
        assert_eq!(t.title, "Review knowledge procedures/deploy: Deploy safely");
        assert_eq!(t.owner, tasks::Owner::Agent("cto".into()));
        assert!(t.brief.contains("agent:ops proposes sharing procedure"));
        assert!(t.brief.contains("knowledge_get(\"procedures/deploy\")"));
        assert!(t.brief.contains("knowledge_approve(\"procedures/deploy\")"));
        assert!(t.done_when.is_some());

        let reverted = knowledge::KnowledgeProposal {
            reverted: true,
            ..p
        };
        let t2 = knowledge_review_task(&reverted, tasks::Owner::User);
        assert_eq!(t2.owner, tasks::Owner::User);
        assert!(t2.brief.contains("reverting it to `proposed`"));
    }
}
