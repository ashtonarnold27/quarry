//! Shows a plan, and what it did.

use std::fmt::Write;

use crate::exec::OpStats;
use crate::exec::build::Measured;
use crate::plan::SubqueryKind;
use crate::plan::physical::{Op, Plan, QueryPlan};

/// One operator of a plan, ready to be shown.
#[derive(Clone, Debug)]
pub struct PlanNode {
    /// The number by which measurements and events refer to it.
    pub id: usize,
    pub name: String,
    pub detail: String,
    /// Conditions that are checked on top.
    pub filter: Option<String>,
    /// How it relates to the operator above, if it is not a plain input.
    pub role: Option<String>,
    pub estimated_rows: f64,
    pub cost: f64,
    pub columns: Vec<String>,
    pub stats: Option<OpStats>,
    pub children: Vec<PlanNode>,
}

impl PlanNode {
    fn find(&mut self, id: usize) -> Option<&mut Self> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter_mut().find_map(|child| child.find(id))
    }
}

/// A plan with everything that led to it and, if it ran, what happened.
#[derive(Clone, Debug)]
pub struct Report {
    pub plan: QueryPlan,
    pub measured: Option<Measured>,
    /// Milliseconds that planning took, if there was a clock.
    pub planning: Option<f64>,
}

impl Report {
    /// The plan as a tree. Subqueries hang below the root.
    pub fn tree(&self) -> PlanNode {
        let mut number = 0;
        let mut laterals = Vec::new();
        let mut root = self.node(&self.plan.root, None, &mut number, &mut laterals);
        let mut subqueries = Vec::new();
        for (i, subplan) in self.plan.subplans.iter().enumerate() {
            let what = match subplan.kind {
                SubqueryKind::Scalar => "value",
                SubqueryKind::Exists => "exists",
                SubqueryKind::In(_) => "in",
                SubqueryKind::Rows(_) => "rows",
            };
            let when = if subplan.params.is_empty() {
                "runs once".into()
            } else {
                format!("runs for each {}", self.plan.columns.labels(&subplan.params))
            };
            let role = format!("subquery {} ({what}), {when}", i + 1);
            subqueries.push(self.node(&subplan.plan, Some(role), &mut number, &mut laterals));
        }
        // An inner subquery comes before the one around it, so what a lateral
        // join reads is complete by the time it finds its place.
        while !subqueries.is_empty() {
            let i = self.plan.subplans.len() - subqueries.len();
            let mut node = subqueries.remove(0);
            match laterals.iter().find(|(subplan, _)| *subplan == i) {
                Some((_, id)) => {
                    node.role = Some(format!(
                        "for each {}",
                        self.plan.columns.labels(&self.plan.subplans[i].params)
                    ));
                    let mut trees = subqueries.iter_mut().chain([&mut root]);
                    let parent = trees.find_map(|tree| tree.find(*id));
                    parent.expect("the join is in the plan").children.push(node);
                }
                None => root.children.push(node),
            }
        }
        root
    }

    /// Also notes which operator is the lateral join of which subquery.
    fn node(
        &self,
        plan: &Plan,
        role: Option<String>,
        number: &mut usize,
        laterals: &mut Vec<(usize, usize)>,
    ) -> PlanNode {
        let id = *number;
        *number += 1;
        let columns = &self.plan.columns;
        let (name, detail) = plan.describe(columns);
        if let Op::Lateral { subplan, .. } = plan.op {
            laterals.push((subplan, id));
        }
        PlanNode {
            id,
            name,
            detail,
            filter: plan.residual(columns),
            role,
            estimated_rows: plan.rows,
            cost: plan.cost,
            columns: plan.columns.iter().map(|id| columns.label(*id)).collect(),
            stats: self.measured.as_ref().map(|m| m.stats[id]),
            children: plan
                .inputs()
                .into_iter()
                .map(|input| self.node(input, None, number, laterals))
                .collect(),
        }
    }

    /// The plan as lines of text.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        show(&self.tree(), 0, &mut lines);
        lines
    }
}

fn show(node: &PlanNode, depth: usize, lines: &mut Vec<String>) {
    let pad = "  ".repeat(depth);
    if let Some(role) = &node.role {
        lines.push(format!("{pad}{role}:"));
    }
    let arrow = if depth == 0 { "" } else { "-> " };
    let mut line = format!("{pad}{arrow}{}", node.name);
    if !node.detail.is_empty() {
        let _ = write!(line, " {}", node.detail);
    }
    let _ = write!(line, "  (cost {:.1}, about {:.0} rows)", node.cost, node.estimated_rows);
    if let Some(stats) = &node.stats {
        if stats.loops == 0 {
            line.push_str(" (never ran)");
        } else {
            let _ = write!(line, " (rows {}", stats.rows);
            if stats.loops > 1 {
                let _ = write!(line, ", loops {}", stats.loops);
            }
            let _ = write!(line, ", {:.2} ms", stats.time);
            if stats.page_hits + stats.page_misses > 0 {
                let _ = write!(line, ", pages {}", stats.page_hits + stats.page_misses);
            }
            if stats.jumped > 0 {
                let _ = write!(line, ", looked up {} keys instead", stats.jumped);
            }
            line.push(')');
        }
    }
    lines.push(line);
    if let Some(filter) = &node.filter {
        lines.push(format!("{pad}   filter: {filter}"));
    }
    for child in &node.children {
        show(child, depth + 1, lines);
    }
}
