//! Headless snapshot scenes (`--scene NAME`), kept out of `main.rs`.

use std::path::PathBuf;
use std::time::SystemTime;

use openexplorer_gdrive::Quota;
use openexplorer_gdrive::store::StoredAccount;
use openexplorer_i18n::t;

use crate::model::{Entry, Location};
use crate::{State, batch_rename, init, media_rename, rules_rename, servers, telegram, tips};

pub(crate) mod dialogs;
mod main_scenes;
pub(crate) mod media;
pub(crate) mod plugins;

pub(crate) type Scene = (&'static str, fn(&mut State));

pub(crate) use main_scenes::MAIN;
#[cfg(test)]
pub(crate) use media::tone_wav;
#[cfg(test)]
pub(crate) use plugins::{
    plugins_flatten_confirm_scene, plugins_options_scene, plugins_permissions_scene,
    plugins_settings_scene, plugins_transfer_confirm_scene,
};

/// A release's body as GitHub serves it, for the `update-available` scene: part of 0.7.0's
/// changelog, then the list GitHub adds, which the update window leaves out.
const SCENE_RELEASE_BODY: &str = "Open Explorer 0.7.0 adds folder sync and batch rename, and drag and drop now works like Windows Explorer.

### Before you update

- On Windows, if your user name has letters like ã, é or ç, the automatic update from 0.6.0 or older fails. Download the 0.7.0 installer from this release's page and run it once; your settings and accounts stay. From then on, updates install on their own.

### Folder sync

- New Sync tab: compare two folders and make them match.
- Each side can be a folder on your computer, in a cloud or on a server.
- Mirror one side, sync both ways, or set your own rules.

### Fixes

- Switching folders no longer shows the old folder fading out over the new one.
- Bug fixes and other minor improvements.

## What's Changed
* Merge folder synchronization by @orezraey in https://github.com/orezraey/OpenExplorer/pull/30

**Full Changelog**: https://github.com/orezraey/OpenExplorer/compare/v0.6.0...v0.7.0
";

pub(super) fn scene_account(email: &str, name: &str) -> StoredAccount {
    StoredAccount { email: email.into(), name: name.into(), client_id: String::new() }
}

pub(super) fn default_account() -> StoredAccount {
    scene_account("voce@gmail.com", "Você")
}

pub(super) fn scene_file(name: &str, size: Option<u64>) -> Entry {
    Entry {
        id: name.into(),
        name: name.into(),
        is_dir: false,
        size,
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    }
}

pub(super) fn scene_quota(limit: Option<u64>, usage: u64, in_drive: u64, in_trash: u64) -> Option<Quota> {
    Some(Quota { limit, usage, in_drive, in_trash })
}

/// A scene of the Renomear window in `mode`, over a few made-up files with a search typed.
fn batch_rename_scene(s: &mut State, mode: batch_rename::Mode) {
    *s = init();
    let file = |name: &str| scene_file(name, Some(1024));
    let items = ["PAD-Relatório-Parte I.pdf", "PAD-Relatório-Parte II.pdf", "Foto 2026-01-03.jpg", "notas.txt"].map(file).to_vec();
    let mut br = batch_rename::BatchRename::new(Location::Local(PathBuf::from("C:/tmp")), items, Vec::new());
    br.mode = mode;
    br.search = rune::TextEdit::new("PAD-");
    if mode == batch_rename::Mode::Rules {
        use rules_rename::{Rule, RuleConfig, RuleKind};
        br.rules.rules = [RuleKind::Replace, RuleKind::Serialize, RuleKind::Case].map(|kind| Rule::new(RuleConfig::default_for(kind))).to_vec();
        br.rules.selected = Some(1);
    }
    s.batch_rename = Some(Box::new(br));
}

fn rename_media_popup(s: &mut State, popup: media_rename::MediaPopup) {
    batch_rename_scene(s, batch_rename::Mode::Media);
    if let Some(b) = &mut s.batch_rename {
        b.media.popup = Some(popup);
    }
}

fn rename_rules_popup(s: &mut State, popup: rules_rename::RulesPopup) {
    batch_rename_scene(s, batch_rename::Mode::Rules);
    if let Some(b) = &mut s.batch_rename {
        b.rules.popup = Some(popup);
    }
}

/// A scene of the rule editor: adding a rule of `kind`, in Renomear's Avançado.
fn rule_editor_scene(s: &mut State, kind: rules_rename::RuleKind) {
    // The window's own state stands in for the main window's until it opens: a scene draws
    // from a whole one.
    *s = init();
    let mut br = batch_rename::BatchRename::new(Location::Local(PathBuf::from("C:/tmp")), Vec::new(), Vec::new());
    br.mode = batch_rename::Mode::Rules;
    br.rules.editor = rules_rename::RuleEditorState::from_config(rules_rename::RuleConfig::default_for(kind));
    s.batch_rename = Some(Box::new(br));
}

/// A few Drive items for the scenes of Drive's views.
pub(super) fn view_sample() -> Vec<Entry> {
    let ago = |days: u64| Some(SystemTime::now() - std::time::Duration::from_secs(days * 86_400));
    let e = |id: &str, name: &str, is_dir: bool, size: Option<u64>, days, mime: Option<&str>| Entry {
        id: id.into(),
        name: name.into(),
        is_dir,
        size,
        modified: ago(days),
        target: None,
        mime: mime.map(str::to_string),
        md5: None,
        starred: false,
        drive_origin: None,
    };
    vec![
        e("f1", "Projetos antigos", true, None, 40, None),
        e("f2", "Relatório 2025.pdf", false, Some(1_204_330), 12, None),
        e("f3", "Orçamento", false, None, 3, Some("application/vnd.google-apps.spreadsheet")),
        e("f4", "foto_praia.jpg", false, Some(3_480_112), 90, None),
    ]
}

pub(crate) const ACCOUNT: &[Scene] = &[
    ("add-account", |s| servers::ask_add(s)),
    ("gdrive-menu", |s| {
        let mut f = servers::Form::new();
        f.open_group = Some(servers::Provider::GoogleDrive);
        s.open_account_form(f);
    }),
    ("onedrive-menu", |s| {
        let mut f = servers::Form::new();
        f.open_group = Some(servers::Provider::OneDrive);
        s.open_account_form(f);
    }),
    ("add-account-nas", |s| {
        let mut f = servers::Form::new();
        f.category = servers::Category::Nas;
        s.open_account_form(f);
    }),
    ("add-account-search", |s| {
        let mut f = servers::Form::new();
        f.filter = rune::TextEdit::new("drive");
        s.open_account_form(f);
    }),
    ("add-gdrive", |s| {
        let mut f = servers::Form::for_variant(servers::ProviderVariant::GoogleDriveCustom);
        f.custom_oauth = true;
        s.open_account_form(f);
    }),
    // Google Drive and Dropbox with their app already set up, as most people see them.
    ("add-gdrive-ready", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::GoogleDrive);
        f.custom_oauth = false;
        s.open_account_form(f);
    }),
    // Tips: Telegram's app steps pressed open, Dropbox's under the pointer, Drive's
    // banner's.
    ("telegram-tip", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Telegram);
        f.tip = Some(tips::Tip::pinned("tg-app"));
        s.open_account_form(f);
    }),
    ("dropbox-tip", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Dropbox);
        f.custom_oauth = true;
        f.tip = Some(tips::Tip::hovered("dropbox-app"));
        s.open_account_form(f);
    }),
    ("gdrive-about", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::GoogleDrive);
        f.custom_oauth = false;
        f.tip = Some(tips::Tip::hovered("about"));
        s.open_account_form(f);
    }),
    ("b2-tip", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::B2);
        f.tip = Some(tips::Tip::pinned("b2-key"));
        s.open_account_form(f);
    }),
    ("onedrive-tip", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::OneDrive);
        f.custom_oauth = true;
        let mut tip = tips::Tip::pinned("od-app");
        tip.copied = Some(("User.Read".into(), None));
        f.tip = Some(tip);
        s.open_account_form(f);
    }),
    ("dropbox-ready", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Dropbox);
        f.custom_oauth = false;
        s.open_account_form(f);
    }),
    ("box-add", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Box);
        f.custom_oauth = true;
        s.open_account_form(f);
    }),
    ("box-tip", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Box);
        f.custom_oauth = true;
        f.tip = Some(tips::Tip::pinned("box-app"));
        s.open_account_form(f);
    }),
    ("box-ready", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Box);
        f.custom_oauth = false;
        s.open_account_form(f);
    }),
    ("add-nextcloud", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Nextcloud);
        f.host = rune::TextEdit::new("cloud.exemplo.com");
        f.user = rune::TextEdit::new("ana");
        s.open_account_form(f);
    }),
    ("add-server", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Sftp);
        f.host = rune::TextEdit::new("nas.local");
        f.user = rune::TextEdit::new("ana");
        f.password = rune::TextEdit::new("segredo").secure();
        s.open_account_form(f);
    }),
    ("add-server-smb", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Smb);
        f.host = rune::TextEdit::new("nas.local");
        f.folder = rune::TextEdit::new("Fotos");
        f.user = rune::TextEdit::new("ana");
        f.password = rune::TextEdit::new("segredo").secure();
        s.open_account_form(f);
    }),
    ("add-server-smb-empty", |s| s.open_account_form(servers::Form::for_provider(servers::Provider::Smb))),
    // Plain FTP, with its warning; and a NAS's own certificate, turned down: the form shows it
    // and asks to trust it.
    ("add-server-ftp", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Ftp);
        f.protocol = openexplorer_remote::Protocol::Ftp;
        f.host = rune::TextEdit::new("192.168.0.10");
        f.error = Some("192.168.0.10 recusou o usuário ou a senha.".into());
        s.open_account_form(f);
    }),
    ("add-server-cert", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::WebDav);
        f.protocol = openexplorer_remote::Protocol::Davs;
        f.host = rune::TextEdit::new("nas.local");
        f.user = rune::TextEdit::new("ana");
        f.untrusted = Some(openexplorer_remote::Rejected {
            fingerprint: "75:25:66:B8:60:50:B3:6B:5E:1A:58:FE:38:DE:1A:DB:F5:D6:86:41:DC:8C:9F:50:75:A6:E5:33:69:5A:A6:36".into(),
            why: "não foi emitido por uma autoridade conhecida (é um certificado próprio)".into(),
        });
        s.open_account_form(f);
    }),
    // Adding a Dropbox account before its app is set up.
    ("dropbox-add", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Dropbox);
        f.custom_oauth = true;
        f.error = Some("App do Dropbox não configurado.".into());
        s.open_account_form(f);
    }),
    ("mega-add", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Mega);
        f.user = rune::TextEdit::new("voce@exemplo.com");
        f.password = rune::TextEdit::new("segredo").secure();
        f.needs_code = true;
        f.error = Some(openexplorer_mega::Refused::NeedsCode.text());
        s.open_account_form(f);
    }),
    ("s3-add", |s| {
        let mut f = servers::Form::for_variant(servers::ProviderVariant::S3Aws);
        f.user = rune::TextEdit::new("AKIAIOSFODNN7EXAMPLE");
        f.password = rune::TextEdit::new("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY").secure();
        s.open_account_form(f);
    }),
    ("s3-r2", |s| {
        let mut f = servers::Form::for_variant(servers::ProviderVariant::S3CloudflareR2);
        f.host = rune::TextEdit::new("https://0123456789abcdef.r2.cloudflarestorage.com");
        f.user = rune::TextEdit::new("r2-access-key-example");
        f.password = rune::TextEdit::new("r2-secret-key-example").secure();
        f.s3_bucket = rune::TextEdit::new("media-archive");
        s.open_account_form(f);
    }),
    ("seafile-add", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Seafile);
        f.host = rune::TextEdit::new("https://cloud.seafile.com");
        f.user = rune::TextEdit::new("ana@exemplo.com");
        f.password = rune::TextEdit::new("segredo").secure();
        s.open_account_form(f);
    }),
    ("seafile-2fa", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Seafile);
        f.host = rune::TextEdit::new("https://cloud.seafile.com");
        f.user = rune::TextEdit::new("ana@exemplo.com");
        f.password = rune::TextEdit::new("segredo").secure();
        f.needs_code = true;
        f.error = Some(openexplorer_seafile::Refused::NeedsCode.text());
        s.open_account_form(f);
    }),
    // Adding a B2 key, turned down.
    ("b2-add", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::B2);
        f.user = rune::TextEdit::new("0051a2b3c4d5e6f0000000001");
        f.password = rune::TextEdit::new("K005abcdefghijklmnopqrstuvwxyz0").secure();
        f.error = Some(openexplorer_i18n::t!("common.the_key_id_or_the").into());
        s.open_account_form(f);
    }),
    // Connecting a Telegram account: its first step, its code, its password.
    ("telegram-add", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Telegram);
        f.client_id = rune::TextEdit::new("1234567");
        f.client_secret = rune::TextEdit::new("0123456789abcdef0123456789abcdef").secure();
        f.user = rune::TextEdit::new("+55 11 99999-8888");
        s.open_account_form(f);
    }),
    ("telegram-code", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Telegram);
        f.user = rune::TextEdit::new("+55 11 99999-8888");
        f.telegram = telegram::Stage::Code;
        f.error = Some(openexplorer_i18n::t!("common.the_code_doesnt_match").into());
        s.open_account_form(f);
    }),
    ("telegram-password", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::Telegram);
        f.telegram = telegram::Stage::Password { hint: "gato".into() };
        f.password = rune::TextEdit::new("segredo").secure();
        s.open_account_form(f);
    }),
    // Adding a OneDrive account before an app registration is set up.
    ("onedrive-add", |s| {
        let mut f = servers::Form::for_provider(servers::Provider::OneDrive);
        f.custom_oauth = true;
        f.error = Some(t!("main.onedrive_oauth_client_not_set").into());
        s.open_account_form(f);
    }),
];

pub(crate) const BATCH_RENAME: &[Scene] = &[
    ("rename-simple", |s| batch_rename_scene(s, batch_rename::Mode::Simple)),
    ("batch-rename-readonly", |s| {
        batch_rename_scene(s, batch_rename::Mode::Simple);
        if let Some(b) = &mut s.batch_rename {
            b.read_only = true;
        }
    }),
    ("rename-media", |s| batch_rename_scene(s, batch_rename::Mode::Media)),
    ("rename-rules", |s| batch_rename_scene(s, batch_rename::Mode::Rules)),
    ("rename-media-match", |s| rename_media_popup(s, media_rename::MediaPopup::MatchMenu)),
    ("rename-media-presets", |s| rename_media_popup(s, media_rename::MediaPopup::PresetsMenu)),
    ("rename-media-format", |s| rename_media_popup(s, media_rename::MediaPopup::EditFormat)),
    ("rename-media-preferences", |s| rename_media_popup(s, media_rename::MediaPopup::Preferences)),
    ("rename-media-select", |s| rename_media_popup(s, media_rename::MediaPopup::SelectMatch)),
    ("rename-media-analyze", |s| rename_media_popup(s, media_rename::MediaPopup::Analyze)),
    ("rename-rules-presets", |s| rename_rules_popup(s, rules_rename::RulesPopup::Presets)),
    ("rename-rules-analyze", |s| rename_rules_popup(s, rules_rename::RulesPopup::Analyze)),
    ("rename-rules-comment", |s| rename_rules_popup(s, rules_rename::RulesPopup::Comment(1))),
];

pub(crate) const RULE_EDITOR: &[Scene] = &[
    ("rule-padding", |s| rule_editor_scene(s, rules_rename::RuleKind::Padding)),
    ("rule-serialize", |s| rule_editor_scene(s, rules_rename::RuleKind::Serialize)),
    ("rule-meta-tags", |s| {
        rule_editor_scene(s, rules_rename::RuleKind::Insert);
        if let Some(b) = &mut s.batch_rename {
            b.rules.editor.meta_target = Some(rules_rename::MetaTagTarget::InsertText);
        }
    }),
    ("rule-insert", |s| rule_editor_scene(s, rules_rename::RuleKind::Insert)),
    ("rule-delete", |s| rule_editor_scene(s, rules_rename::RuleKind::Delete)),
    ("rule-remove", |s| rule_editor_scene(s, rules_rename::RuleKind::Remove)),
    ("rule-replace", |s| rule_editor_scene(s, rules_rename::RuleKind::Replace)),
    ("rule-rearrange", |s| rule_editor_scene(s, rules_rename::RuleKind::Rearrange)),
    ("rule-extension", |s| rule_editor_scene(s, rules_rename::RuleKind::Extension)),
    ("rule-strip", |s| rule_editor_scene(s, rules_rename::RuleKind::Strip)),
    ("rule-case", |s| rule_editor_scene(s, rules_rename::RuleKind::Case)),
    ("rule-random", |s| rule_editor_scene(s, rules_rename::RuleKind::Random)),
    ("rule-clean-up", |s| rule_editor_scene(s, rules_rename::RuleKind::CleanUp)),
    ("rule-translit", |s| rule_editor_scene(s, rules_rename::RuleKind::Translit)),
    ("rule-reformat-date", |s| rule_editor_scene(s, rules_rename::RuleKind::ReformatDate)),
    ("rule-regex", |s| rule_editor_scene(s, rules_rename::RuleKind::Regex)),
    ("rule-pascal-script", |s| rule_editor_scene(s, rules_rename::RuleKind::PascalScript)),
    ("rule-user-input", |s| rule_editor_scene(s, rules_rename::RuleKind::UserInput)),
    ("rule-mapping", |s| rule_editor_scene(s, rules_rename::RuleKind::Mapping)),
    // Serializar with its numbering menu open, and the search narrowing the rules.
    ("rule-serialize-menu", |s| {
        rule_editor_scene(s, rules_rename::RuleKind::Serialize);
        if let Some(b) = &mut s.batch_rename {
            b.rules.editor.menu = Some("ser-sys");
        }
    }),
    ("rule-search", |s| {
        rule_editor_scene(s, rules_rename::RuleKind::Replace);
        if let Some(b) = &mut s.batch_rename {
            b.rules.editor.search = rune::TextEdit::new("re");
        }
    }),
];
