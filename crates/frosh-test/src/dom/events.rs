use std::any::Any;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Once;

use dioxus::dioxus_vdom::Event;
use dioxus::html::{
    AnimationData, BeforeInputData, CancelData, ClipboardData, CompositionData, DragData, FileData,
    FocusData, FormData, FormValue, HasFileData, HasFocusData, HasFormData, HasKeyboardData,
    HasMouseData, HtmlEventConverter, ImageData, InteractionElementOffset, InteractionLocation,
    KeyboardData, MediaData, ModifiersInteraction, MountedData, MountedResult, MouseData,
    PlatformEventData, PointerData, PointerInteraction, RenderedElementBacking, ResizeData,
    ScrollData, SelectionData, ToggleData, TouchData, TransitionData, VisibleData, WheelData,
    geometry::{ClientPoint, Coordinates, ElementPoint, PagePoint, ScreenPoint},
    input_data::{MouseButton, MouseButtonSet},
    set_event_converter,
};
use keyboard_types::{Code, Key, Location, Modifiers, NamedKey};

use super::stubs_pointer::EmptyEventData;
use super::{ListenerBinding, NodeId, TestDocument};

/// Result of dispatching a DOM event across target and ancestors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventOutcome {
    pub default_prevented: bool,
    pub propagation_stopped: bool,
    pub listeners_invoked: usize,
}

/// Backing object inside [`MountedData`] for elements in a [`TestDocument`].
#[derive(Clone)]
pub struct HeadlessMountedData {
    pub doc: TestDocument,
    pub node_id: NodeId,
}

impl RenderedElementBacking for HeadlessMountedData {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn set_focus(&self, focus: bool) -> Pin<Box<dyn Future<Output = MountedResult<()>>>> {
        if focus {
            self.doc.set_focused(Some(self.node_id));
        } else if self.doc.focused() == Some(self.node_id) {
            self.doc.set_focused(None);
        }
        Box::pin(async { Ok(()) })
    }
}

#[derive(Clone, Debug, Default)]
pub struct HeadlessMouseData {
    pub modifiers: Modifiers,
    pub trigger_button: Option<MouseButton>,
    pub held_buttons: MouseButtonSet,
    pub client: (f64, f64),
}

impl InteractionLocation for HeadlessMouseData {
    fn client_coordinates(&self) -> ClientPoint {
        ClientPoint::new(self.client.0, self.client.1)
    }

    fn page_coordinates(&self) -> PagePoint {
        PagePoint::new(self.client.0, self.client.1)
    }

    fn screen_coordinates(&self) -> ScreenPoint {
        ScreenPoint::new(self.client.0, self.client.1)
    }
}

impl InteractionElementOffset for HeadlessMouseData {
    fn element_coordinates(&self) -> ElementPoint {
        ElementPoint::new(self.client.0, self.client.1)
    }

    fn coordinates(&self) -> Coordinates {
        Coordinates::new(
            self.screen_coordinates(),
            self.client_coordinates(),
            self.element_coordinates(),
            self.page_coordinates(),
        )
    }
}

impl ModifiersInteraction for HeadlessMouseData {
    fn modifiers(&self) -> Modifiers {
        self.modifiers
    }
}

impl PointerInteraction for HeadlessMouseData {
    fn held_buttons(&self) -> MouseButtonSet {
        self.held_buttons
    }

    fn trigger_button(&self) -> Option<MouseButton> {
        self.trigger_button
    }
}

impl HasMouseData for HeadlessMouseData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct HeadlessFormData {
    pub value: String,
    pub values: Vec<(String, FormValue)>,
}

impl HasFileData for HeadlessFormData {
    fn files(&self) -> Vec<FileData> {
        Vec::new()
    }
}

impl HasFormData for HeadlessFormData {
    fn value(&self) -> String {
        self.value.clone()
    }

    fn valid(&self) -> bool {
        !self.value.is_empty()
    }

    fn values(&self) -> Vec<(String, FormValue)> {
        self.values.clone()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Clone, Debug)]
pub struct HeadlessKeyboardData {
    pub key: Key,
    pub code: Code,
    pub modifiers: Modifiers,
    pub location: Location,
    pub is_auto_repeating: bool,
    pub is_composing: bool,
}

impl Default for HeadlessKeyboardData {
    fn default() -> Self {
        Self {
            key: Key::Named(NamedKey::Unidentified),
            code: Code::Unidentified,
            modifiers: Modifiers::empty(),
            location: Location::Standard,
            is_auto_repeating: false,
            is_composing: false,
        }
    }
}

impl ModifiersInteraction for HeadlessKeyboardData {
    fn modifiers(&self) -> Modifiers {
        self.modifiers
    }
}

impl HasKeyboardData for HeadlessKeyboardData {
    fn key(&self) -> Key {
        self.key.clone()
    }

    fn code(&self) -> Code {
        self.code
    }

    fn location(&self) -> Location {
        self.location
    }

    fn is_auto_repeating(&self) -> bool {
        self.is_auto_repeating
    }

    fn is_composing(&self) -> bool {
        self.is_composing
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HeadlessFocusData;

impl HasFocusData for HeadlessFocusData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct HeadlessEventConverter;

impl HtmlEventConverter for HeadlessEventConverter {
    fn convert_animation_data(&self, _event: &PlatformEventData) -> AnimationData {
        AnimationData::new(EmptyEventData)
    }

    fn convert_before_input_data(&self, _event: &PlatformEventData) -> BeforeInputData {
        BeforeInputData::new(EmptyEventData)
    }

    fn convert_cancel_data(&self, _event: &PlatformEventData) -> CancelData {
        CancelData::new(EmptyEventData)
    }

    fn convert_clipboard_data(&self, _event: &PlatformEventData) -> ClipboardData {
        ClipboardData::new(EmptyEventData)
    }

    fn convert_composition_data(&self, _event: &PlatformEventData) -> CompositionData {
        CompositionData::new(EmptyEventData)
    }

    fn convert_drag_data(&self, _event: &PlatformEventData) -> DragData {
        DragData::new(EmptyEventData)
    }

    fn convert_focus_data(&self, event: &PlatformEventData) -> FocusData {
        if let Some(data) = event.downcast::<HeadlessFocusData>() {
            FocusData::new(*data)
        } else {
            FocusData::new(HeadlessFocusData)
        }
    }

    fn convert_form_data(&self, event: &PlatformEventData) -> FormData {
        if let Some(data) = event.downcast::<HeadlessFormData>() {
            FormData::new(data.clone())
        } else {
            FormData::new(HeadlessFormData::default())
        }
    }

    fn convert_image_data(&self, _event: &PlatformEventData) -> ImageData {
        ImageData::new(EmptyEventData)
    }

    fn convert_keyboard_data(&self, event: &PlatformEventData) -> KeyboardData {
        if let Some(data) = event.downcast::<HeadlessKeyboardData>() {
            KeyboardData::new(data.clone())
        } else {
            KeyboardData::new(HeadlessKeyboardData::default())
        }
    }

    fn convert_media_data(&self, _event: &PlatformEventData) -> MediaData {
        MediaData::new(EmptyEventData)
    }

    fn convert_mounted_data(&self, event: &PlatformEventData) -> MountedData {
        if let Some(data) = event.downcast::<HeadlessMountedData>() {
            MountedData::new(data.clone())
        } else {
            MountedData::new(HeadlessMountedData {
                doc: TestDocument::empty(),
                node_id: NodeId(0),
            })
        }
    }

    fn convert_mouse_data(&self, event: &PlatformEventData) -> MouseData {
        if let Some(data) = event.downcast::<HeadlessMouseData>() {
            MouseData::new(data.clone())
        } else {
            MouseData::new(HeadlessMouseData::default())
        }
    }

    fn convert_pointer_data(&self, _event: &PlatformEventData) -> PointerData {
        PointerData::new(EmptyEventData)
    }

    fn convert_resize_data(&self, _event: &PlatformEventData) -> ResizeData {
        ResizeData::new(EmptyEventData)
    }

    fn convert_scroll_data(&self, _event: &PlatformEventData) -> ScrollData {
        ScrollData::new(EmptyEventData)
    }

    fn convert_selection_data(&self, _event: &PlatformEventData) -> SelectionData {
        SelectionData::new(EmptyEventData)
    }

    fn convert_toggle_data(&self, _event: &PlatformEventData) -> ToggleData {
        ToggleData::new(EmptyEventData)
    }

    fn convert_touch_data(&self, _event: &PlatformEventData) -> TouchData {
        TouchData::new(EmptyEventData)
    }

    fn convert_transition_data(&self, _event: &PlatformEventData) -> TransitionData {
        TransitionData::new(EmptyEventData)
    }

    fn convert_visible_data(&self, _event: &PlatformEventData) -> VisibleData {
        VisibleData::new(EmptyEventData)
    }

    fn convert_wheel_data(&self, _event: &PlatformEventData) -> WheelData {
        WheelData::new(EmptyEventData)
    }
}

/// Ensures the global Dioxus [`HtmlEventConverter`] is installed for headless tests.
pub fn ensure_event_converter() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        set_event_converter(Box::new(HeadlessEventConverter));
    });
}

pub fn event_bubbles(name: &str) -> bool {
    !matches!(
        name,
        "focus" | "blur" | "mounted" | "mouseenter" | "mouseleave" | "load" | "error"
    )
}

/// Walks `target` (and its ancestors if `bubbles`) and invokes `invoke` for each
/// matching listener, respecting `event.stop_propagation()` and recording
/// `event.prevent_default()`.
pub fn dispatch_dom_event(
    doc: &TestDocument,
    target: NodeId,
    event_name: &str,
    payload: PlatformEventData,
    bubbles: bool,
    mut invoke: impl FnMut(&ListenerBinding, &Event<PlatformEventData>),
) -> EventOutcome {
    ensure_event_converter();
    let event = Event::new(Rc::new(payload), bubbles);
    let path = if bubbles {
        doc.ancestors(target)
    } else {
        vec![target]
    };

    let mut listeners_invoked = 0usize;
    let mut dispatched_islands = HashSet::new();
    for node in path {
        let bindings = doc.listeners(node, event_name);
        for binding in &bindings {
            // Dioxus's `Runtime::handle_event` bubbles within a single VirtualDom,
            // so dispatch once per island at its innermost listening target.
            if bubbles && !dispatched_islands.insert(binding.island_id) {
                continue;
            }
            invoke(binding, &event);
            listeners_invoked += 1;
        }
        if !event.propagates() {
            break;
        }
    }

    EventOutcome {
        default_prevented: !event.default_action_enabled(),
        propagation_stopped: !event.propagates(),
        listeners_invoked,
    }
}
