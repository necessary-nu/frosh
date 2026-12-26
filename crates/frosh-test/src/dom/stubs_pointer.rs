use std::any::Any;

use dioxus::html::{
    DataTransfer, FileData, HasClipboardData, HasDataTransferData, HasDragData, HasFileData,
    HasMouseData, HasPointerData, HasTouchData, HasWheelData, InteractionElementOffset,
    InteractionLocation, ModifiersInteraction, NativeDataTransfer, PointerInteraction, TouchPoint,
    geometry::{ClientPoint, Coordinates, ElementPoint, PagePoint, ScreenPoint, WheelDelta},
    input_data::{MouseButton, MouseButtonSet},
};
use keyboard_types::Modifiers;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct EmptyEventData;

struct EmptyDataTransfer;

impl NativeDataTransfer for EmptyDataTransfer {
    fn get_data(&self, _format: &str) -> Option<String> {
        None
    }
    fn set_data(&self, _format: &str, _data: &str) -> Result<(), String> {
        Ok(())
    }
    fn clear_data(&self, _format: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn effect_allowed(&self) -> String {
        String::new()
    }
    fn set_effect_allowed(&self, _effect: &str) {}
    fn drop_effect(&self) -> String {
        String::new()
    }
    fn set_drop_effect(&self, _effect: &str) {}
    fn files(&self) -> Vec<FileData> {
        Vec::new()
    }
}

impl InteractionLocation for EmptyEventData {
    fn client_coordinates(&self) -> ClientPoint {
        ClientPoint::new(0.0, 0.0)
    }
    fn page_coordinates(&self) -> PagePoint {
        PagePoint::new(0.0, 0.0)
    }
    fn screen_coordinates(&self) -> ScreenPoint {
        ScreenPoint::new(0.0, 0.0)
    }
}

impl InteractionElementOffset for EmptyEventData {
    fn element_coordinates(&self) -> ElementPoint {
        ElementPoint::new(0.0, 0.0)
    }
    fn coordinates(&self) -> Coordinates {
        Coordinates::new(
            ScreenPoint::new(0.0, 0.0),
            ClientPoint::new(0.0, 0.0),
            ElementPoint::new(0.0, 0.0),
            PagePoint::new(0.0, 0.0),
        )
    }
}

impl ModifiersInteraction for EmptyEventData {
    fn modifiers(&self) -> Modifiers {
        Modifiers::empty()
    }
}

impl PointerInteraction for EmptyEventData {
    fn held_buttons(&self) -> MouseButtonSet {
        MouseButtonSet::empty()
    }
    fn trigger_button(&self) -> Option<MouseButton> {
        None
    }
}

impl HasMouseData for EmptyEventData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasFileData for EmptyEventData {
    fn files(&self) -> Vec<FileData> {
        Vec::new()
    }
}

impl HasDataTransferData for EmptyEventData {
    fn data_transfer(&self) -> DataTransfer {
        DataTransfer::new(EmptyDataTransfer)
    }
}

impl HasClipboardData for EmptyEventData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasDragData for EmptyEventData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasPointerData for EmptyEventData {
    fn pointer_id(&self) -> i32 {
        0
    }
    fn width(&self) -> f64 {
        0.0
    }
    fn height(&self) -> f64 {
        0.0
    }
    fn pressure(&self) -> f32 {
        0.0
    }
    fn tangential_pressure(&self) -> f32 {
        0.0
    }
    fn tilt_x(&self) -> i32 {
        0
    }
    fn tilt_y(&self) -> i32 {
        0
    }
    fn twist(&self) -> i32 {
        0
    }
    fn pointer_type(&self) -> String {
        "mouse".to_owned()
    }
    fn is_primary(&self) -> bool {
        true
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasTouchData for EmptyEventData {
    fn touches(&self) -> Vec<TouchPoint> {
        Vec::new()
    }
    fn touches_changed(&self) -> Vec<TouchPoint> {
        Vec::new()
    }
    fn target_touches(&self) -> Vec<TouchPoint> {
        Vec::new()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasWheelData for EmptyEventData {
    fn delta(&self) -> WheelDelta {
        WheelDelta::pixels(0.0, 0.0, 0.0)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
