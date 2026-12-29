//! Plans and what they did.

use quarry::exec::Event;
use quarry::explain::{PlanNode, Report};
use quarry::plan::rules::Sketch;

use crate::json::{Json, object};

pub fn report(report: &Report) -> Json {
    let steps = report.plan.steps.iter().map(|step| {
        object! { name: step.name, about: step.about, plan: sketch(&step.plan) }
    });
    let alternatives = report.plan.alternatives.iter().map(|a| {
        object! {
            subject: &*a.subject,
            name: &*a.name,
            detail: &*a.detail,
            rows: a.rows,
            cost: a.cost,
            chosen: a.chosen,
        }
    });
    let events = report.measured.iter().flat_map(|m| &m.events).map(event);
    object! {
        planning: report.planning,
        steps: Json::list(steps),
        alternatives: Json::list(alternatives),
        plan: node(&report.tree()),
        events: Json::list(events),
    }
}

fn sketch(sketch: &Sketch) -> Json {
    object! {
        name: &*sketch.name,
        detail: &*sketch.detail,
        children: Json::list(sketch.children.iter().map(self::sketch)),
    }
}

fn node(plan: &PlanNode) -> Json {
    let stats = plan.stats.map(|s| {
        object! {
            rows: s.rows,
            loops: s.loops,
            cut: s.cut_short,
            time: s.time,
            hits: s.page_hits,
            misses: s.page_misses,
            jumped: s.jumped,
        }
    });
    object! {
        id: plan.id,
        name: &*plan.name,
        detail: &*plan.detail,
        filter: plan.filter.as_deref(),
        role: plan.role.as_deref(),
        rows: plan.estimated_rows,
        cost: plan.cost,
        columns: plan.columns.clone(),
        stats: stats,
        children: Json::list(plan.children.iter().map(node)),
    }
}

/// Events are many, so they are lists: operator, then a row, a page or nothing.
fn event(event: &Event) -> Json {
    match event {
        Event::Row { op, row } => {
            Json::List(vec![(*op).into(), Json::list(row.iter().take(6).map(Json::from))])
        }
        Event::Page { op, page, hit } => {
            Json::List(vec![(*op).into(), (*page).into(), (*hit).into()])
        }
        Event::Done { op } => Json::List(vec![(*op).into()]),
    }
}
