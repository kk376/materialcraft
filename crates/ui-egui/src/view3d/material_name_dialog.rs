//! Materials ▸ Add: the dialog that names a new material of the 3D view's scene

use craft_ui::contract::{Bind, Show as _, ShowContainer as _};
use craft_ui::dialog::HeldAnswer;
use craft_ui::form::{Field, FieldGroup};
use craft_ui::patterns::form_dialogs::FormDialog;
use craft_ui::text::TextField;
use serde_json::json;

use super::material_name::MaterialName;
use crate::{MaterialCraftApp, i18n::tr};

/// The open dialog: the draft name and the answer to OK while the command runs
#[derive(Default)]
pub(super) struct MaterialNameDialog {
    draft: MaterialName,
    held: HeldAnswer<MaterialName>,
}

/// Opens the dialog
pub(super) fn open(app: &mut MaterialCraftApp) {
    app.view3d.naming_material = Some(MaterialNameDialog::default());
}

/// Shows the dialog while it is open; OK adds the material, on no mesh part yet
pub(crate) fn show(app: &mut MaterialCraftApp, ui: &mut egui::Ui) {
    let Some(MaterialNameDialog { mut draft, mut held }) = app.view3d.naming_material.take() else { return };

    let named = !draft.0.trim().is_empty();
    let output = FormDialog::new(tr("Enter Material Name"), Bind::bound(&mut draft)).held(&mut held).ok_enabled(named).show(ui, |ui, _, draft| {
        let _ = FieldGroup::new(tr("Enter Material Name")).show(ui, |ui, _| {
            let _ = Field::new(tr("Material Name:")).show(ui, |ui, _| {
                let _ = TextField::new(tr("Material Name:"), Bind::bound(&mut draft.0)).show(ui);
            });
        });
        !draft.0.trim().is_empty()
    });

    if output.closed.is_some() {
        return;
    }

    if let Some(filed) = held.take() {
        if app.run("view.3d.material.add", json!({"name": filed.0.trim()})).is_some() {
            held.answer(Ok(()));
            if held.finish().is_some() {
                return;
            }
        } else {
            // `app.run` already showed the engine's reason
            held.refuse(tr("The material could not be added.").into(), filed);
        }
    }

    app.view3d.naming_material = Some(MaterialNameDialog { draft, held });
}
