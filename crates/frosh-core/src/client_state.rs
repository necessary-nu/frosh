use std::collections::BTreeMap;

use crate::json::{Json, JsonRef, Node, Writer, tag};

/// What a response sent for its islands, as the client keeps it: the server's
/// `FroshPageState`. References in it have no marks.
#[derive(Clone, Debug, Default)]
pub struct ClientState {
    pub islands: Vec<ClientIsland>,
    /// As the server wrote them. Only JS reads these.
    pub js_islands: Vec<Json>,
    pub signals: BTreeMap<String, Json>,
}

#[derive(Clone, Debug)]
pub struct ClientIsland {
    pub id: usize,
    pub name: String,
    pub props: Json,
}

impl ClientIsland {
    fn read(island: JsonRef<'_>) -> Option<Self> {
        let Node::Object(fields) = island.node() else {
            return None;
        };
        let Node::Unsigned(id) = fields.get("id")?.node() else {
            return None;
        };
        Some(Self {
            id: id as usize,
            name: fields.get("name")?.as_str()?.to_owned(),
            props: fields.get("props")?.into(),
        })
    }
}

impl ClientState {
    pub fn read(state: JsonRef<'_>) -> Self {
        let mut read = Self::default();
        let Node::Object(fields) = state.node() else {
            return read;
        };
        for (key, value) in fields {
            match (key, value.node()) {
                ("islands", Node::Array(islands)) => {
                    read.islands.extend(islands.filter_map(ClientIsland::read));
                }
                ("js_islands", Node::Array(islands)) => {
                    read.js_islands.extend(islands.map(Json::from));
                }
                ("signals", Node::Object(signals)) => {
                    for (id, value) in signals {
                        read.signals.insert(id.to_owned(), value.into());
                    }
                }
                _ => {}
            }
        }
        read
    }

    /// What `hydrateJsIslands` in js/runtime.js reads.
    pub fn for_js_islands(&self) -> Json {
        let mut writer = Writer::default();
        let state = writer.open(tag::OBJECT);
        writer.key("js_islands");
        let islands = writer.open(tag::ARRAY);
        for island in &self.js_islands {
            writer.value(island.as_ref());
        }
        writer.close(islands);
        writer.key("signals");
        let signals = writer.open(tag::OBJECT);
        for (id, value) in &self.signals {
            writer.key(id);
            writer.value(value.as_ref());
        }
        writer.close_object(signals);
        writer.close_object(state);
        writer.finish()
    }
}
