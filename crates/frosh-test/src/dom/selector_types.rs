use std::borrow::Borrow;
use std::fmt;

use cssparser::{ParseError, ToCss};
use precomputed_hash::PrecomputedHash;
use selectors::parser::{
    NonTSPseudoClass, Parser as SelectorParserTrait, PseudoElement, SelectorImpl,
    SelectorParseErrorKind,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CssString(pub(crate) String);

impl From<&str> for CssString {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl AsRef<str> for CssString {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for CssString {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl ToCss for CssString {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        cssparser::serialize_string(&self.0, dest)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CssLocalName(pub(crate) String);

impl From<&str> for CssLocalName {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl AsRef<str> for CssLocalName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for CssLocalName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl PrecomputedHash for CssLocalName {
    fn precomputed_hash(&self) -> u32 {
        let mut h: u32 = 2166136261;
        for b in self.0.as_bytes() {
            h ^= u32::from(*b);
            h = h.wrapping_mul(16777619);
        }
        h
    }
}

impl ToCss for CssLocalName {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        dest.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestPseudoClass {
    Checked,
    Disabled,
    Enabled,
    Focus,
    Link,
    AnyLink,
}

impl ToCss for TestPseudoClass {
    fn to_css<W: fmt::Write>(&self, dest: &mut W) -> fmt::Result {
        match self {
            Self::Checked => dest.write_str(":checked"),
            Self::Disabled => dest.write_str(":disabled"),
            Self::Enabled => dest.write_str(":enabled"),
            Self::Focus => dest.write_str(":focus"),
            Self::Link => dest.write_str(":link"),
            Self::AnyLink => dest.write_str(":any-link"),
        }
    }
}

impl NonTSPseudoClass for TestPseudoClass {
    type Impl = TestSelectorImpl;

    fn is_active_or_hover(&self) -> bool {
        false
    }

    fn is_user_action_state(&self) -> bool {
        matches!(self, Self::Focus)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestPseudoElement;

impl ToCss for TestPseudoElement {
    fn to_css<W: fmt::Write>(&self, _dest: &mut W) -> fmt::Result {
        Ok(())
    }
}

impl PseudoElement for TestPseudoElement {
    type Impl = TestSelectorImpl;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestSelectorImpl;

impl SelectorImpl for TestSelectorImpl {
    type ExtraMatchingData<'a> = ();
    type AttrValue = CssString;
    type Identifier = CssLocalName;
    type LocalName = CssLocalName;
    type NamespaceUrl = CssLocalName;
    type NamespacePrefix = CssLocalName;
    type BorrowedLocalName = str;
    type BorrowedNamespaceUrl = str;
    type NonTSPseudoClass = TestPseudoClass;
    type PseudoElement = TestPseudoElement;
}

pub(crate) struct TestSelectorParser;

impl<'i> SelectorParserTrait<'i> for TestSelectorParser {
    type Impl = TestSelectorImpl;
    type Error = SelectorParseErrorKind<'i>;

    fn parse_is_and_where(&self) -> bool {
        true
    }

    fn parse_has(&self) -> bool {
        true
    }

    fn parse_non_ts_pseudo_class(
        &self,
        location: cssparser::SourceLocation,
        name: cssparser::CowRcStr<'i>,
    ) -> Result<TestPseudoClass, ParseError<'i, Self::Error>> {
        match name.to_ascii_lowercase().as_str() {
            "checked" => Ok(TestPseudoClass::Checked),
            "disabled" => Ok(TestPseudoClass::Disabled),
            "enabled" => Ok(TestPseudoClass::Enabled),
            "focus" => Ok(TestPseudoClass::Focus),
            "link" => Ok(TestPseudoClass::Link),
            "any-link" => Ok(TestPseudoClass::AnyLink),
            _ => Err(location.new_custom_error(
                SelectorParseErrorKind::UnsupportedPseudoClassOrElement(name),
            )),
        }
    }
}
