//! Bounded tree indexing and target resolution shared by action evaluation and forms.
use std::collections::BTreeMap;

use hyperchad_actions::{ElementTarget, Target};
use hyperchad_transformer::{
    Container,
    selector::{SelectorTree, Step, matches_chain, parse},
};

use super::{ActionError, ActionLimits, Source, Work};

pub(super) fn at<'a>(root: &'a Container, path: &[usize]) -> Option<&'a Container> {
    let mut node = root;
    for index in path {
        node = node.children.get(*index)?;
    }
    Some(node)
}
pub(super) fn at_mut<'a>(root: &'a mut Container, path: &[usize]) -> Option<&'a mut Container> {
    let mut node = root;
    for index in path {
        node = node.children.get_mut(*index)?;
    }
    Some(node)
}
pub(super) fn index(
    root: &Container,
    limits: &ActionLimits,
) -> Result<BTreeMap<String, Vec<usize>>, ActionError> {
    let mut result = BTreeMap::new();
    let mut stack = vec![(root, Vec::new())];
    while let Some((node, path)) = stack.pop() {
        if result.len() >= limits.max_nodes || path.len() > limits.max_depth {
            return Err(ActionError::Limit("document nodes/depth"));
        }
        let key = crate::layout::node_key(node, &path);
        if key.len() > limits.max_value_bytes {
            return Err(ActionError::Limit("node key"));
        }
        if result.insert(key, path.clone()).is_some() {
            return Err(ActionError::Invalid("duplicate node key".into()));
        }
        if node.children.len() > limits.max_nodes.saturating_sub(result.len()) {
            return Err(ActionError::Limit("document children"));
        }
        for (i, child) in node.children.iter().enumerate().rev() {
            let mut path = path.clone();
            path.push(i);
            stack.push((child, path));
        }
    }
    Ok(result)
}

impl Work<'_> {
    pub(super) fn target_text(
        &self,
        target: &Target,
        source: &Source,
    ) -> Result<String, ActionError> {
        match target {
            Target::Literal(text) => {
                self.text(text)?;
                Ok(text.clone())
            }
            Target::Ref(name) => self
                .engine
                .variables
                .get(&(source.key.clone(), name.clone()))
                .ok_or_else(|| ActionError::Missing(format!("variable {name}")))?
                .string(),
        }
    }
    pub(super) fn targets(
        &mut self,
        target: &ElementTarget,
        source: &Source,
        depth: usize,
    ) -> Result<Vec<Vec<usize>>, ActionError> {
        self.step(depth)?;
        // The DSL lowers methods on stored element references to ById(Ref).
        // Preserve the resolved element instead of coercing it to a scalar ID.
        if let ElementTarget::ById(Target::Ref(name)) = target
            && let Some(super::eval::Datum::Element(path)) = self
                .engine
                .variables
                .get(&(source.key.clone(), name.clone()))
        {
            at(self.root, path).ok_or(ActionError::InvalidSource)?;
            return Ok(vec![path.clone()]);
        }
        let result = match target {
            ElementTarget::SelfTarget => vec![source.path.clone()],
            ElementTarget::LastChild => {
                let node = at(self.root, &source.path).ok_or(ActionError::InvalidSource)?;
                let index = node
                    .children
                    .len()
                    .checked_sub(1)
                    .ok_or_else(|| ActionError::Missing("last child".into()))?;
                let mut path = source.path.clone();
                path.push(index);
                vec![path]
            }
            ElementTarget::Selector(selector) => {
                let text = self.target_text(selector, source)?;
                return self.select(&text, source, depth + 1);
            }
            ElementTarget::ById(reference)
            | ElementTarget::Class(reference)
            | ElementTarget::ChildClass(reference) => {
                let text = self.target_text(reference, source)?;
                let mut found = Vec::new();
                let mut paths: Vec<_> = self.index.values().cloned().collect();
                paths.sort();
                for path in paths {
                    self.step(depth + 1)?;
                    let node = at(self.root, &path).ok_or(ActionError::InvalidSource)?;
                    let matched = match target {
                        ElementTarget::ById(_) => node.str_id.as_ref() == Some(&text),
                        ElementTarget::Class(_) => node.classes.contains(&text),
                        ElementTarget::ChildClass(_) => {
                            // Match querySelectorAll on the source element, as the web
                            // renderer does: nested descendants, but never the source itself.
                            path.len() > source.path.len()
                                && path.starts_with(&source.path)
                                && node.classes.contains(&text)
                        }
                        _ => false,
                    };
                    if matched {
                        if found.len() >= self.engine.limits.max_entries {
                            return Err(ActionError::Limit("target matches"));
                        }
                        found.push(path);
                    }
                }
                if matches!(target, ElementTarget::ById(_)) && found.len() > 1 {
                    return Err(ActionError::Invalid("ambiguous string ID".into()));
                }
                found
            }
            ElementTarget::Id(id) => {
                let mut found = Vec::new();
                for path in self.index.values() {
                    if at(self.root, path).is_some_and(|node| node.id == *id) {
                        found.push(path.clone());
                    }
                }
                if found.len() > 1 {
                    return Err(ActionError::Invalid("ambiguous numeric ID".into()));
                }
                found
            }
        };
        if result.is_empty() {
            return Err(ActionError::Missing("action target".into()));
        }
        Ok(result)
    }

    /// CSS subset with explicit rejection of unsupported syntax. Supports selector lists,
    /// ID/class/tag/attribute compound selectors and child/descendant combinators.
    pub(super) fn select(
        &mut self,
        selector: &str,
        source: &Source,
        depth: usize,
    ) -> Result<Vec<Vec<usize>>, ActionError> {
        self.text(selector)?;
        if matches!(selector, "self" | "this" | ":scope") {
            return Ok(vec![source.path.clone()]);
        }
        let groups = parse(selector).map_err(|error| ActionError::Selector(error.0))?;
        let mut result = Vec::new();
        let mut paths: Vec<_> = self.index.values().cloned().collect();
        paths.sort();
        for path in paths {
            self.step(depth)?;
            let mut matches = false;
            for group in &groups {
                if matches_group(
                    self.root,
                    &path,
                    group,
                    source,
                    &mut self.steps,
                    &self.engine.limits,
                )? {
                    matches = true;
                    break;
                }
            }
            if matches {
                if result.len() >= self.engine.limits.max_entries {
                    return Err(ActionError::Limit("selector matches"));
                }
                result.push(path);
            }
        }
        if result.is_empty() {
            return Err(ActionError::Missing(format!("selector {selector}")));
        }
        Ok(result)
    }
}

/// Bmux's child-index paths as a shared selector tree.
struct PathTree<'a> {
    root: &'a Container,
    scope: &'a [usize],
}

impl<'a> SelectorTree for PathTree<'a> {
    type Node = &'a [usize];
    fn container(&self, path: &'a [usize]) -> Option<&Container> {
        at(self.root, path)
    }
    fn parent(&self, path: &'a [usize]) -> Option<&'a [usize]> {
        path.split_last().map(|(_, parent)| parent)
    }
    fn is_scope(&self, path: &'a [usize]) -> bool {
        path == self.scope
    }
}

fn matches_group(
    root: &Container,
    path: &[usize],
    chain: &[Step],
    source: &Source,
    steps: &mut usize,
    limits: &ActionLimits,
) -> Result<bool, ActionError> {
    let tree = PathTree {
        root,
        scope: &source.path,
    };
    matches_chain(&tree, path, chain, &mut |chain: &[Step]| {
        *steps = steps.saturating_add(1);
        if *steps > limits.max_steps || chain.len() > limits.max_depth {
            return Err(ActionError::Limit("selector steps/depth"));
        }
        Ok(())
    })
}
