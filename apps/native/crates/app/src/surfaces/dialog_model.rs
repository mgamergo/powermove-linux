//! Portable sheet description primitives shared by native presenters.

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DialogId(pub String);
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WindowId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativePiece {
    Sheet,
    TextField,
    /// Several lines of prose (an About): a sheet-wide editor under its title.
    TextArea,
    NumberField,
    PopUpButton,
    Radio,
    Checkbox,
    ColourWell,
}
/// Whether an editable control streams intermediate text changes. End-of-edit
/// commits are part of the sheet contract either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditPolicy {
    pub continuous: bool,
}
impl EditPolicy {
    pub const CONTINUOUS: Self = Self { continuous: true };
    pub const END_EDITING: Self = Self { continuous: false };
}
impl Default for EditPolicy {
    fn default() -> Self {
        Self::CONTINUOUS
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub id: String,
    pub label: String,
    pub piece: NativePiece,
    pub values: Vec<String>,
    /// The chosen entry of a pop-up's `values`.
    pub selected: usize,
    pub unit: String,
    pub placeholder: Option<&'static str>,
    pub enabled: bool,
    pub description: Option<String>,
    /// The description is a warning (drawn in the warning colour).
    pub warning: bool,
    pub tooltip: Option<&'static str>,
    pub error: Option<&'static str>,
    /// A secure text field (`NSSecureTextField`): what is typed never shows.
    pub secure: bool,
    pub edit_policy: EditPolicy,
}
impl Field {
    pub fn new(id: &str, label: &str, piece: NativePiece, values: Vec<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            piece,
            values,
            selected: 0,
            unit: String::new(),
            placeholder: None,
            enabled: true,
            description: None,
            warning: false,
            tooltip: None,
            error: None,
            secure: false,
            edit_policy: EditPolicy::CONTINUOUS,
        }
    }
    pub fn number(id: &str, label: &str, values: Vec<String>, unit: &str) -> Self {
        Self {
            unit: unit.into(),
            ..Self::new(id, label, NativePiece::NumberField, values)
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    pub id: &'static str,
    pub label: &'static str,
    pub default: bool,
    pub destructive: bool,
    pub enabled: bool,
}
impl Button {
    pub fn action(label: &'static str) -> Self {
        Self {
            id: "apply",
            label,
            default: true,
            destructive: false,
            enabled: true,
        }
    }
    pub fn cancel(default: bool) -> Self {
        Self {
            id: "cancel",
            label: "Cancel",
            default,
            destructive: false,
            enabled: true,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct FieldGroup {
    pub title: &'static str,
    pub fields: Vec<&'static str>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Surface {
    pub id: DialogId,
    pub owner: WindowId,
    /// An export alert is a sheet on the Export sheet, not on its editor.
    pub parent_sheet: Option<DialogId>,
    pub piece: NativePiece,
    pub title: String,
    pub line: Option<String>,
    pub fields: Vec<Field>,
    pub groups: Vec<FieldGroup>,
    /// Display order as specified. Default is explicit, independent of order.
    pub buttons: Vec<Button>,
    pub width_token: &'static str,
    pub inset_token: &'static str,
    pub value_column_token: &'static str,
    pub first_selected: Option<String>,
    pub expression_editor: bool,
    pub result_line: Option<String>,
    pub result_error: bool,
    /// A sheet-wide problem (a failed sign-in, a publish check) under the fields.
    pub warning: Option<String>,
    /// Whether Return/Escape in a focused text editor dispatch the sheet's
    /// configured default/cancel actions. Most sheets leave this off so Return
    /// can edit text normally.
    pub sheet_keys: bool,
}
impl Surface {
    pub fn sheet(
        id: DialogId,
        owner: WindowId,
        title: &str,
        fields: Vec<Field>,
        action: &'static str,
    ) -> Self {
        let first_selected = fields.first().map(|f| f.id.clone());
        Self {
            id,
            owner,
            parent_sheet: None,
            piece: NativePiece::Sheet,
            title: title.into(),
            line: None,
            fields,
            groups: vec![],
            buttons: vec![Button::cancel(false), Button::action(action)],
            width_token: "metrics.sheet_width",
            inset_token: "metrics.sheet_inset",
            value_column_token: "metrics.sheet_value_column",
            first_selected,
            expression_editor: false,
            result_line: None,
            result_error: false,
            warning: None,
            sheet_keys: false,
        }
    }
    pub fn valid(&mut self) {
        let valid = self.fields.iter().all(|f| f.error.is_none());
        if let Some(b) = self.buttons.iter_mut().find(|b| b.id == "apply") {
            b.enabled = valid;
        }
    }
}

/// A number as a field shows it: at most two decimals, none trailing
/// (`73.53`, `29.97`, `10`). The exact value stays while the text does.
/// The kit's own reading at two places, so a sheet and a panel field (a
/// duration in Settings, in Properties) never read the same value apart.
pub fn number_text(n: f64) -> String {
    crate::v4_compile::NumberFacts {
        precision: Some(2),
        ..Default::default()
    }
    .text(n)
}

#[cfg(test)]
mod tests {
    use super::number_text;

    /// At most two decimals, as New Project shows them too; the exact value
    /// stays while the text is left as shown
    /// (`a_frame_exact_duration_reads_short_opens_quiet_and_survives_apply`).
    #[test]
    fn sheet_numbers_show_at_most_two_decimals() {
        assert_eq!(number_text(10.), "10");
        assert_eq!(number_text(0.1), "0.1");
        assert_eq!(number_text(30000. / 1001.), "29.97");
        assert_eq!(number_text(2206. / 30.), "73.53");
        assert_eq!(number_text(-0.0001), "0");
    }
}
