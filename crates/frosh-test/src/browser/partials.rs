use std::collections::HashMap;

use frosh_core::{ClientState, PartialMode, PartialRegion, parse_partial_regions};

use crate::dom::{NodeId, NodeKind, TestDocument};
use crate::islands::IslandRuntime;
use crate::islands::head_host::{head_key_of, same_head_element};
use crate::islands::runtime::parse_client_state;
use crate::islands::slot_host::ResponseSource;

/// Decoded parts of a `Frosh-Partial: true` HTML response.
pub struct ParsedPartialResponse {
    pub head_delta_html: Option<String>,
    pub regions: Vec<PartialRegion>,
    pub slot_templates_html: String,
    pub state: ClientState,
}

/// Parses a `Frosh-Partial` wire body delimited by `<!--frosh-part-<16hex>-->`.
pub fn parse_partial_response(body: &str) -> Option<ParsedPartialResponse> {
    let trimmed = body.trim_end();
    let delim_start = trimmed.rfind("<!--frosh-part-")?;
    let delim = &trimmed[delim_start..];
    if !delim.ends_with("-->") {
        return None;
    }

    let mut head_delta_html = None;
    let mut regions = Vec::new();
    let mut slot_templates_html = String::new();
    let mut state = ClientState::default();

    for part in trimmed[..delim_start].split(delim) {
        let piece = part.trim();
        if piece.is_empty() {
            continue;
        }
        if piece.starts_with("<template data-frosh-head-delta=") {
            if let Some(open_end) = piece.find('>')
                && let Some(close) = piece.rfind("</template>")
            {
                head_delta_html = Some(piece[open_end + 1..close].to_owned());
            }
        } else if piece.starts_with("<script id=\"__FROSH_STATE__\"") {
            if let Some(open_end) = piece.find('>')
                && let Some(close) = piece.rfind("</script>")
                && let Ok(parsed) = parse_client_state(&piece[open_end + 1..close])
            {
                state = parsed;
            }
        } else if piece.starts_with("<template data-frosh-slot=") {
            slot_templates_html.push_str(piece);
        } else if let Ok(found) = parse_partial_regions(piece)
            && !found.is_empty()
        {
            regions.extend(found);
        }
    }

    Some(ParsedPartialResponse {
        head_delta_html,
        regions,
        slot_templates_html,
        state,
    })
}

#[derive(Clone, Debug)]
struct PartialRange {
    parent: NodeId,
    start_comment: NodeId,
    end_comment: NodeId,
}

fn find_partial_ranges(doc: &TestDocument) -> HashMap<String, PartialRange> {
    let mut ranges = HashMap::new();
    let root = doc.document_node();
    collect_ranges(doc, root, &mut ranges);
    ranges
}

fn collect_ranges(doc: &TestDocument, parent: NodeId, out: &mut HashMap<String, PartialRange>) {
    let children = doc.children(parent);
    let mut stack: Vec<(String, NodeId)> = Vec::new();
    for child in children {
        let comment = match &doc.inner.borrow().nodes[child.0].kind {
            NodeKind::Comment(text) => Some(text.clone()),
            _ => None,
        };
        if let Some(text) = comment {
            if let Some(rest) = text.strip_prefix("frosh-partial:") {
                if let Some((name, _mode_str)) = rest.rsplit_once(':') {
                    stack.push((name.to_owned(), child));
                }
            } else if text == "/frosh-partial"
                && let Some((name, start_comment)) = stack.pop()
            {
                out.insert(
                    name,
                    PartialRange {
                        parent,
                        start_comment,
                        end_comment: child,
                    },
                );
            }
        } else {
            collect_ranges(doc, child, out);
        }
    }
}

pub fn has_matching_region(doc: &TestDocument, parsed: &ParsedPartialResponse) -> bool {
    let ranges = find_partial_ranges(doc);
    parsed.regions.iter().any(|r| ranges.contains_key(&r.name))
}

/// Applies a parsed partial response onto `runtime`, preserving keyed islands,
/// swapping regions according to mode, merging head deltas, and re-hydrating.
pub fn apply_partial_swap(
    runtime: &mut IslandRuntime,
    parsed: &ParsedPartialResponse,
    current_path: &str,
) -> usize {
    let doc = runtime.document().clone();
    let ranges = find_partial_ranges(&doc);
    let mut swapped_parents = Vec::new();
    let mut matched = 0usize;

    for region in &parsed.regions {
        let Some(range) = ranges.get(&region.name) else {
            continue;
        };
        matched += 1;
        let ctx_tag = doc
            .tag_name(range.parent)
            .unwrap_or_else(|| "div".to_owned());
        let incoming = doc.parse_fragment(&ctx_tag, &region.inner_html);
        let mode = region.mode;

        if mode == PartialMode::Replace {
            let existing =
                nodes_between(&doc, range.parent, range.start_comment, range.end_comment);
            let mut kept_by_key: HashMap<(String, String), NodeId> = HashMap::new();
            for &node in &existing {
                collect_keyed_islands(&doc, node, &mut kept_by_key);
            }

            let mut used_kept = Vec::new();
            let mut final_nodes = Vec::with_capacity(incoming.len());
            for node in incoming {
                let replaced = reuse_kept_islands(&doc, node, &mut kept_by_key, &mut used_kept);
                final_nodes.push(replaced);
            }

            // Unmount any islands inside replaced nodes that were not kept.
            for &node in &existing {
                if !used_kept.contains(&node) {
                    unmount_unkept(&doc, runtime, node, &used_kept);
                }
            }
            for node in existing {
                if !used_kept.contains(&node) {
                    doc.remove(node);
                }
            }

            for node in final_nodes {
                doc.insert_before(range.end_comment, node);
            }
        } else if mode == PartialMode::Append {
            for node in incoming {
                doc.insert_before(range.end_comment, node);
            }
        } else {
            let mut anchor = range.start_comment;
            for node in incoming {
                doc.insert_after(anchor, node);
                anchor = node;
            }
        }
        swapped_parents.push(range.parent);
    }

    if let Some(head_html) = &parsed.head_delta_html {
        apply_head_delta(&doc, head_html);
    }

    let mut extra_slots = HashMap::new();
    if !parsed.slot_templates_html.is_empty()
        && let Some(body) = doc.body()
    {
        let templates = doc.parse_fragment("body", &parsed.slot_templates_html);
        let container = doc.create_element("div");
        for tpl in templates {
            doc.append_child(container, tpl);
        }
        extra_slots = ResponseSource::collect_templates(&doc, container);
        for tpl in doc.children(container) {
            doc.append_child(body, tpl);
        }
    }

    let root = doc.document_node();
    runtime.hydrate_in_root(root, parsed.state.clone(), extra_slots, true);
    update_active_links(&doc, current_path);
    let _ = swapped_parents;
    matched
}

fn nodes_between(doc: &TestDocument, parent: NodeId, start: NodeId, end: NodeId) -> Vec<NodeId> {
    let children = doc.children(parent);
    let Some(s_idx) = children.iter().position(|&c| c == start) else {
        return Vec::new();
    };
    let Some(e_idx) = children.iter().position(|&c| c == end) else {
        return Vec::new();
    };
    if s_idx + 1 >= e_idx {
        return Vec::new();
    }
    children[s_idx + 1..e_idx].to_vec()
}

fn collect_keyed_islands(
    doc: &TestDocument,
    node: NodeId,
    out: &mut HashMap<(String, String), NodeId>,
) {
    if let (Some(key), Some(name)) = (
        doc.attr(node, "data-frosh-key"),
        doc.attr(node, "data-frosh-island"),
    ) {
        out.insert((key, name), node);
    }
    for child in doc.children(node) {
        collect_keyed_islands(doc, child, out);
    }
}

fn reuse_kept_islands(
    doc: &TestDocument,
    incoming: NodeId,
    kept_by_key: &mut HashMap<(String, String), NodeId>,
    used: &mut Vec<NodeId>,
) -> NodeId {
    if let (Some(key), Some(name)) = (
        doc.attr(incoming, "data-frosh-key"),
        doc.attr(incoming, "data-frosh-island"),
    ) && let Some(live) = kept_by_key.remove(&(key, name))
    {
        if let Some(new_id) = doc.attr(incoming, "data-frosh-id") {
            doc.set_attr(live, "data-frosh-id", &new_id);
        }
        doc.set_attr(live, "data-frosh-hydrated", "kept");
        used.push(live);
        return live;
    }

    let children = doc.children(incoming);
    for child in children {
        let replacement = reuse_kept_islands(doc, child, kept_by_key, used);
        if replacement != child {
            doc.replace_with(child, &[replacement]);
        }
    }
    incoming
}

fn unmount_unkept(
    doc: &TestDocument,
    runtime: &mut IslandRuntime,
    node: NodeId,
    used_kept: &[NodeId],
) {
    if used_kept.contains(&node) {
        return;
    }
    if doc.attr(node, "data-frosh-island").is_some() {
        runtime.unmount_in(node, true);
        return;
    }
    for child in doc.children(node) {
        unmount_unkept(doc, runtime, child, used_kept);
    }
}

fn apply_head_delta(doc: &TestDocument, head_html: &str) {
    let Some(head) = doc.head() else {
        return;
    };
    let incoming = doc.parse_fragment("head", head_html);
    for node in incoming {
        if doc.tag_name(node).is_none() {
            continue;
        }
        let key = head_key_of(doc, node);
        let existing = doc.children(head);
        if let Some(ref k) = key
            && let Some(conflict) = existing
                .iter()
                .rev()
                .copied()
                .find(|&el| head_key_of(doc, el).as_deref() == Some(k.as_str()))
        {
            doc.replace_with(conflict, &[node]);
            continue;
        }
        if existing
            .iter()
            .any(|&el| doc.tag_name(el).is_some() && same_head_element(doc, el, node))
        {
            continue;
        }
        doc.append_child(head, node);
    }
}

pub fn update_active_links(doc: &TestDocument, current_path: &str) {
    let current = normalize_path(current_path);
    let Ok(links) = doc.query_all("a[href]") else {
        return;
    };
    for link in links {
        let Some(href) = doc.attr(link, "href") else {
            continue;
        };
        if !href.starts_with('/') || href.starts_with("//") {
            continue;
        }
        let target_path = href.split(['?', '#']).next().unwrap_or(&href);
        let normalized = normalize_path(target_path);
        if normalized == current {
            doc.set_attr(link, "data-current", "true");
            doc.set_attr(link, "aria-current", "page");
            doc.remove_attr(link, "data-ancestor");
        } else if normalized != "/"
            && current.starts_with(normalized.as_str())
            && current.as_bytes().get(normalized.len()) == Some(&b'/')
        {
            doc.remove_attr(link, "data-current");
            doc.remove_attr(link, "aria-current");
            doc.set_attr(link, "data-ancestor", "true");
        } else {
            doc.remove_attr(link, "data-current");
            doc.remove_attr(link, "aria-current");
            doc.remove_attr(link, "data-ancestor");
        }
    }
}

fn normalize_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}
