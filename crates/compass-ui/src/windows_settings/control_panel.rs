use super::{Destination, WindowsSetting};
use compass_core::fold;
use std::collections::{HashMap, HashSet};

// The Start menu has both as apps.
const WINDOWS_TOOLS: &str = "::{D20EA4E1-3957-11D2-A40B-0C5020524153}";
const TASK_MANAGER: &str = "{E9C71548-B580-43B2-ACDB-1BA924002754}";

const COMMON_WORD: usize = 10;

pub struct Listed {
    pub id: String,
    pub name: String,
    pub tool: Option<String>,
    pub words: String,
    pub item: Vec<u8>,
}

pub fn build(mut tools: Vec<Listed>, mut tasks: Vec<Listed>) -> Vec<WindowsSetting> {
    tools.retain(|tool| {
        let own = tool.id.strip_prefix("::").is_some_and(is_guid);
        own && tool.id != WINDOWS_TOOLS && has_name(tool)
    });
    let names: HashSet<String> = tools.iter().map(|tool| fold(&tool.name)).collect();
    tasks.retain(|task| {
        let known = names.contains(&fold(&task.name));
        is_guid(&task.id) && task.id != TASK_MANAGER && has_name(task) && !known
    });
    let common = common_words(&tasks);
    let tools = tools.into_iter().map(|tool| setting(tool, false, &common));
    let tasks = tasks.into_iter().map(|task| setting(task, true, &common));
    tools.chain(tasks).collect()
}

fn is_guid(text: &str) -> bool {
    text.len() == 38 && text.starts_with('{') && text.ends_with('}')
}

// The Shell gives an item without a name its parsing name instead.
fn has_name(listed: &Listed) -> bool {
    !listed.name.is_empty() && !listed.name.starts_with("::{")
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(';')
        .map(str::trim)
        .filter(|word| !word.is_empty())
}

fn common_words(tasks: &[Listed]) -> HashSet<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for task in tasks {
        let distinct: HashSet<String> = words(&task.words).map(fold).collect();
        for word in distinct {
            *counts.entry(word).or_default() += 1;
        }
    }
    counts.retain(|_, count| *count > COMMON_WORD);
    counts.into_keys().collect()
}

fn setting(listed: Listed, task: bool, common: &HashSet<String>) -> WindowsSetting {
    let words = words(&listed.words)
        .filter(|word| !common.contains(&fold(word)))
        .map(str::to_owned)
        .collect();
    WindowsSetting {
        id: listed.id,
        destination: Destination::ControlPanel {
            item: listed.item,
            task,
        },
        names: vec![listed.name],
        words,
        symbol: None,
        page_name: listed.tool.filter(|_| task),
    }
}

#[cfg(test)]
mod tests;
