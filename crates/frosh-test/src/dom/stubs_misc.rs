use std::any::Any;

use dioxus::html::{
    HasAnimationData, HasBeforeInputData, HasCancelData, HasCompositionData, HasImageData,
    HasMediaData, HasResizeData, HasScrollData, HasSelectionData, HasToggleData, HasTransitionData,
    HasVisibleData, InputType,
};

use super::stubs_pointer::EmptyEventData;

impl HasAnimationData for EmptyEventData {
    fn animation_name(&self) -> String {
        String::new()
    }
    fn pseudo_element(&self) -> String {
        String::new()
    }
    fn elapsed_time(&self) -> f32 {
        0.0
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasBeforeInputData for EmptyEventData {
    fn input_type(&self) -> InputType {
        InputType::Unknown(String::new())
    }
    fn data(&self) -> Option<String> {
        None
    }
    fn is_composing(&self) -> bool {
        false
    }
    fn value(&self) -> String {
        String::new()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasCancelData for EmptyEventData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasCompositionData for EmptyEventData {
    fn data(&self) -> String {
        String::new()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasImageData for EmptyEventData {
    fn load_error(&self) -> bool {
        false
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasMediaData for EmptyEventData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasResizeData for EmptyEventData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasScrollData for EmptyEventData {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn scroll_top(&self) -> f64 {
        0.0
    }
    fn scroll_left(&self) -> f64 {
        0.0
    }
    fn scroll_width(&self) -> i32 {
        0
    }
    fn scroll_height(&self) -> i32 {
        0
    }
    fn client_width(&self) -> i32 {
        0
    }
    fn client_height(&self) -> i32 {
        0
    }
}

impl HasSelectionData for EmptyEventData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasToggleData for EmptyEventData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasTransitionData for EmptyEventData {
    fn property_name(&self) -> String {
        String::new()
    }
    fn pseudo_element(&self) -> String {
        String::new()
    }
    fn elapsed_time(&self) -> f32 {
        0.0
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl HasVisibleData for EmptyEventData {
    fn as_any(&self) -> &dyn Any {
        self
    }
}
