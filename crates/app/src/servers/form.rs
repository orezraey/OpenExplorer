//! Adding, changing and removing accounts and servers: the account window's catalog of
//! providers and its form.

use std::path::Path;

use openexplorer_i18n::{t, tr};
use openexplorer_remote::{self as remote, Brand, Protocol, Refusal, Rejected, Server};
use rune::{Icon, TextEdit, Tx};

use crate::accounts::Account;
use crate::model::Location;
use crate::{Msg, State, background, catch_panic};

use super::{Address, folder, parse_address};

/// Category filter tabs in the "Registrar conta" window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Category {
    #[default]
    All,
    Personal,
    Business,
    Nas,
}

impl Category {
    pub const ALL: [Category; 4] = [Category::All, Category::Personal, Category::Business, Category::Nas];

    pub fn label(self) -> &'static str {
        match self {
            Category::All => t!("common.filter_all"),
            Category::Personal => t!("servers.personal"),
            Category::Business => t!("servers.business"),
            Category::Nas => "NAS",
        }
    }

    pub fn icon(self) -> &'static Icon {
        match self {
            Category::All => &crate::icons::CAT_ALL,
            Category::Personal => &crate::icons::CAT_PERSONAL,
            Category::Business => &crate::icons::CAT_BUSINESS,
            Category::Nas => &crate::icons::CAT_NAS,
        }
    }
}

/// Every cloud or server provider offered in the "Registrar conta" window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    GoogleDrive,
    Mega,
    Dropbox,
    B2,
    Box,
    OneDrive,
    Telegram,
    S3,
    Seafile,
    Nextcloud,
    OwnCloud,
    Sftp,
    Smb,
    Ftp,
    WebDav,
    /// A cloud reached through WebDAV, ready-made (see `services.rs`).
    Service(Brand),
}

/// A selectable account or protocol entry (including multi-version variants like Custom Client ID
/// or OneDrive For Business), shown in popular dropdowns and in the A–Z list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderVariant {
    B2,
    Box,
    BoxCustom,
    Dropbox,
    DropboxCustom,
    Ftp,
    Ftps,
    GoogleDrive,
    GoogleDriveCustom,
    Mega,
    Nextcloud,
    OneDrive,
    OneDriveCustom,
    OneDriveBusiness,
    OwnCloud,
    S3AlibabaOss,
    S3Aws,
    S3CloudflareR2,
    S3Custom,
    S3FlexibleEngine,
    S3IdriveE2,
    S3Wasabi,
    Seafile,
    Sftp,
    Smb,
    Telegram,
    WebDav,
    WebDavHttp,
    Service(Brand),
}

impl ProviderVariant {
    /// All supported variants sorted alphabetically (A–Z) for "Todas as nuvens": these and
    /// the services.
    const BUILT_IN: [ProviderVariant; 28] = [
        ProviderVariant::B2,
        ProviderVariant::Box,
        ProviderVariant::BoxCustom,
        ProviderVariant::Dropbox,
        ProviderVariant::DropboxCustom,
        ProviderVariant::Ftp,
        ProviderVariant::Ftps,
        ProviderVariant::GoogleDrive,
        ProviderVariant::GoogleDriveCustom,
        ProviderVariant::Mega,
        ProviderVariant::Nextcloud,
        ProviderVariant::OneDrive,
        ProviderVariant::OneDriveCustom,
        ProviderVariant::OneDriveBusiness,
        ProviderVariant::OwnCloud,
        ProviderVariant::S3AlibabaOss,
        ProviderVariant::S3Aws,
        ProviderVariant::S3CloudflareR2,
        ProviderVariant::S3Custom,
        ProviderVariant::S3FlexibleEngine,
        ProviderVariant::S3IdriveE2,
        ProviderVariant::S3Wasabi,
        ProviderVariant::Seafile,
        ProviderVariant::Sftp,
        ProviderVariant::Smb,
        ProviderVariant::Telegram,
        ProviderVariant::WebDav,
        ProviderVariant::WebDavHttp,
    ];

    /// Every variant, A–Z by label.
    pub fn all_az() -> Vec<ProviderVariant> {
        let mut all: Vec<ProviderVariant> = ProviderVariant::BUILT_IN.into_iter().chain(crate::services::all().iter().map(|s| ProviderVariant::Service(s.brand))).collect();
        all.sort_by_key(|v| v.label().to_lowercase());
        all
    }

    pub fn provider(self) -> Provider {
        match self {
            ProviderVariant::Service(b) => Provider::Service(b),
            ProviderVariant::B2 => Provider::B2,
            ProviderVariant::Box | ProviderVariant::BoxCustom => Provider::Box,
            ProviderVariant::Dropbox | ProviderVariant::DropboxCustom => Provider::Dropbox,
            ProviderVariant::Ftp | ProviderVariant::Ftps => Provider::Ftp,
            ProviderVariant::GoogleDrive | ProviderVariant::GoogleDriveCustom => Provider::GoogleDrive,
            ProviderVariant::Mega => Provider::Mega,
            ProviderVariant::Nextcloud => Provider::Nextcloud,
            ProviderVariant::OneDrive | ProviderVariant::OneDriveBusiness | ProviderVariant::OneDriveCustom => Provider::OneDrive,
            ProviderVariant::OwnCloud => Provider::OwnCloud,
            ProviderVariant::S3Aws
            | ProviderVariant::S3Wasabi
            | ProviderVariant::S3IdriveE2
            | ProviderVariant::S3CloudflareR2
            | ProviderVariant::S3AlibabaOss
            | ProviderVariant::S3FlexibleEngine
            | ProviderVariant::S3Custom => Provider::S3,
            ProviderVariant::Seafile => Provider::Seafile,
            ProviderVariant::Sftp => Provider::Sftp,
            ProviderVariant::Smb => Provider::Smb,
            ProviderVariant::Telegram => Provider::Telegram,
            ProviderVariant::WebDav | ProviderVariant::WebDavHttp => Provider::WebDav,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ProviderVariant::B2 => "Backblaze B2",
            ProviderVariant::Box => "Box",
            ProviderVariant::BoxCustom => "Box Custom Client Id",
            ProviderVariant::Dropbox => "Dropbox",
            ProviderVariant::DropboxCustom => "Dropbox Custom App Key",
            ProviderVariant::Ftp => "FTP",
            ProviderVariant::Ftps => "FTPS",
            ProviderVariant::GoogleDrive => "GoogleDrive",
            ProviderVariant::GoogleDriveCustom => "GoogleDrive Custom Client Id",
            ProviderVariant::Mega => "Mega",
            ProviderVariant::Nextcloud => "Nextcloud",
            ProviderVariant::OneDrive => "OneDrive",
            ProviderVariant::OneDriveCustom => "OneDrive Custom Client Id",
            ProviderVariant::OneDriveBusiness => "OneDrive For Business",
            ProviderVariant::OwnCloud => "OwnCloud",
            ProviderVariant::S3AlibabaOss => "Alibaba Cloud OSS",
            ProviderVariant::S3Aws => "Amazon S3",
            ProviderVariant::S3CloudflareR2 => "Cloudflare R2",
            ProviderVariant::S3Custom => "S3 Compatible",
            ProviderVariant::S3FlexibleEngine => "Flexible Engine",
            ProviderVariant::S3IdriveE2 => "iDrive e2",
            ProviderVariant::S3Wasabi => "Wasabi",
            ProviderVariant::Seafile => "Seafile",
            ProviderVariant::Sftp => "SFTP",
            ProviderVariant::Smb => "SMB",
            ProviderVariant::Telegram => "Telegram",
            ProviderVariant::WebDav => "WebDav",
            ProviderVariant::WebDavHttp => "WebDav (HTTP)",
            ProviderVariant::Service(b) => Provider::Service(b).label(),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ProviderVariant::B2 => t!("servers.use_your_key_id_and"),
            ProviderVariant::Box => t!("servers.sign_in_with_your_box"),
            ProviderVariant::BoxCustom => t!("servers.use_your_own_box_client"),
            ProviderVariant::Dropbox => t!("servers.sign_in_with_your_dropbox"),
            ProviderVariant::DropboxCustom => t!("servers.use_your_own_dropbox_app"),
            ProviderVariant::Ftp => t!("servers.standard_ftp_connection_port_21"),
            ProviderVariant::Ftps => t!("servers.explicit_ftp_with_ssl_tls"),
            ProviderVariant::GoogleDrive => t!("servers.sign_in_with_your_google"),
            ProviderVariant::GoogleDriveCustom => t!("servers.use_your_own_google_cloud"),
            ProviderVariant::Mega => t!("servers.sign_in_with_e_mail"),
            ProviderVariant::Nextcloud => t!("servers.connect_your_nextcloud_server_via"),
            ProviderVariant::OneDrive => t!("servers.sign_in_with_your_personal"),
            ProviderVariant::OneDriveBusiness => t!("servers.sign_in_with_your_work"),
            ProviderVariant::OneDriveCustom => t!("servers.use_your_own_microsoft_entra"),
            ProviderVariant::OwnCloud => t!("servers.connect_your_owncloud_server_via"),
            ProviderVariant::S3Aws => t!("servers.s3_aws_desc"),
            ProviderVariant::S3Wasabi => t!("servers.s3_wasabi_desc"),
            ProviderVariant::S3IdriveE2 => t!("servers.s3_idrive_e2_desc"),
            ProviderVariant::S3CloudflareR2 => t!("servers.s3_cloudflare_r2_desc"),
            ProviderVariant::S3AlibabaOss => t!("servers.s3_alibaba_oss_desc"),
            ProviderVariant::S3FlexibleEngine => t!("servers.s3_flexible_engine_desc"),
            ProviderVariant::S3Custom => t!("servers.s3_custom_desc"),
            ProviderVariant::Seafile => t!("servers.sign_in_to_your_seafile_server"),
            ProviderVariant::Sftp => t!("servers.secure_transfer_over_ssh_port"),
            ProviderVariant::Smb => t!("servers.smb_desc"),
            ProviderVariant::Telegram => t!("servers.private_storage_channel_in_your"),
            ProviderVariant::WebDav => t!("servers.secure_webdav_server_over_https"),
            ProviderVariant::WebDavHttp => t!("servers.unencrypted_webdav_server_port_80"),
            ProviderVariant::Service(b) => Provider::Service(b).subtitle(),
        }
    }

    pub fn icon(self) -> &'static Icon {
        match self {
            ProviderVariant::S3Aws => crate::s3::preset_icon(openexplorer_s3::Preset::Aws),
            ProviderVariant::S3Wasabi => crate::s3::preset_icon(openexplorer_s3::Preset::Wasabi),
            ProviderVariant::S3IdriveE2 => crate::s3::preset_icon(openexplorer_s3::Preset::IdriveE2),
            ProviderVariant::S3CloudflareR2 => crate::s3::preset_icon(openexplorer_s3::Preset::CloudflareR2),
            ProviderVariant::S3AlibabaOss => crate::s3::preset_icon(openexplorer_s3::Preset::AlibabaOss),
            ProviderVariant::S3FlexibleEngine => crate::s3::preset_icon(openexplorer_s3::Preset::FlexibleEngine),
            ProviderVariant::S3Custom => crate::s3::preset_icon(openexplorer_s3::Preset::Custom),
            _ => self.provider().icon(),
        }
    }

    pub fn in_category(self, category: Category) -> bool {
        if let ProviderVariant::Service(b) = self {
            let business = crate::services::of(b).is_some_and(|s| s.business);
            return match category {
                Category::All => true,
                Category::Personal => !business,
                Category::Business => business,
                Category::Nas => false,
            };
        }
        match category {
            Category::All => true,
            Category::Personal => matches!(
                self,
                ProviderVariant::OneDrive
                    | ProviderVariant::OneDriveCustom
                    | ProviderVariant::GoogleDrive
                    | ProviderVariant::GoogleDriveCustom
                    | ProviderVariant::Dropbox
                    | ProviderVariant::DropboxCustom
                    | ProviderVariant::Box
                    | ProviderVariant::BoxCustom
                    | ProviderVariant::Mega
                    | ProviderVariant::Telegram
                    | ProviderVariant::Seafile
                    | ProviderVariant::Nextcloud
                    | ProviderVariant::OwnCloud
            ),
            Category::Business => matches!(
                self,
                ProviderVariant::OneDriveBusiness
                    | ProviderVariant::OneDriveCustom
                    | ProviderVariant::GoogleDrive
                    | ProviderVariant::GoogleDriveCustom
                    | ProviderVariant::Dropbox
                    | ProviderVariant::DropboxCustom
                    | ProviderVariant::Box
                    | ProviderVariant::BoxCustom
                    | ProviderVariant::B2
                    | ProviderVariant::S3Aws
                    | ProviderVariant::S3Wasabi
                    | ProviderVariant::S3IdriveE2
                    | ProviderVariant::S3CloudflareR2
                    | ProviderVariant::S3AlibabaOss
                    | ProviderVariant::S3FlexibleEngine
                    | ProviderVariant::S3Custom
                    | ProviderVariant::Seafile
                    | ProviderVariant::Nextcloud
                    | ProviderVariant::OwnCloud
                    | ProviderVariant::Sftp
                    | ProviderVariant::Smb
                    | ProviderVariant::WebDav
            ),
            Category::Nas => matches!(
                self,
                ProviderVariant::S3Custom
                    | ProviderVariant::Seafile
                    | ProviderVariant::Nextcloud
                    | ProviderVariant::OwnCloud
                    | ProviderVariant::Sftp
                    | ProviderVariant::Smb
                    | ProviderVariant::Ftp
                    | ProviderVariant::Ftps
                    | ProviderVariant::WebDav
                    | ProviderVariant::WebDavHttp
            ),
        }
    }

    pub fn matches_query(self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        let p = self.provider();
        // A word in another version's name picks that version: "ftps" finds FTPS, not plain FTP
        // through the provider's keywords.
        let names_sibling = |w: &str| p.versions().iter().any(|&v| v != self && v.label().to_lowercase().contains(w));
        q.split_whitespace().all(|w| {
            self.label().to_lowercase().contains(w)
                || self.description().to_lowercase().contains(w)
                || (p.matches_word(w) && !names_sibling(w))
        })
    }
}

impl Provider {
    /// Every supported provider in canonical display order.
    pub const ALL: [Provider; 15] = [
        Provider::GoogleDrive,
        Provider::OneDrive,
        Provider::Dropbox,
        Provider::Box,
        Provider::Mega,
        Provider::B2,
        Provider::S3,
        Provider::Telegram,
        Provider::Seafile,
        Provider::Nextcloud,
        Provider::OwnCloud,
        Provider::Sftp,
        Provider::Smb,
        Provider::Ftp,
        Provider::WebDav,
    ];

    /// Featured 8 providers shown as cards in "Nuvens populares" (2 rows × 4 columns).
    pub const POPULAR: [Provider; 8] = [
        Provider::OneDrive,
        Provider::GoogleDrive,
        Provider::Dropbox,
        Provider::B2,
        Provider::Mega,
        Provider::Telegram,
        Provider::Nextcloud,
        Provider::Sftp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Provider::GoogleDrive => "Google Drive",
            Provider::Mega => "Mega",
            Provider::Dropbox => "Dropbox",
            Provider::Box => "Box",
            Provider::B2 => "Backblaze B2",
            Provider::OneDrive => "OneDrive",
            Provider::Telegram => "Telegram",
            Provider::S3 => "S3",
            Provider::Seafile => "Seafile",
            Provider::Nextcloud => "Nextcloud",
            Provider::OwnCloud => "ownCloud",
            Provider::Sftp => "SFTP",
            Provider::Smb => "SMB",
            Provider::Ftp => "FTP",
            Provider::WebDav => "WebDAV",
            Provider::Service(b) => crate::services::of(b).map_or("WebDAV", |s| s.name),
        }
    }

    /// Every provider: these and the WebDAV services.
    pub fn all() -> Vec<Provider> {
        Provider::ALL.into_iter().chain(crate::services::all().iter().map(|s| Provider::Service(s.brand))).collect()
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Provider::GoogleDrive => t!("servers.oauth_in_the_browser"),
            Provider::Mega => t!("servers.e_mail_and_password_end"),
            Provider::Dropbox => t!("servers.oauth_in_the_browser_personal"),
            Provider::Box => t!("servers.box_subtitle"),
            Provider::B2 => t!("servers.object_storage_application_key"),
            Provider::OneDrive => t!("servers.personal_or_work_oauth_in"),
            Provider::Telegram => t!("servers.your_accounts_private_channel_phone"),
            Provider::S3 => t!("servers.s3_subtitle"),
            Provider::Seafile => t!("servers.seafile_subtitle"),
            Provider::Nextcloud => t!("servers.cloud_via_webdav"),
            Provider::OwnCloud => t!("servers.cloud_via_webdav"),
            Provider::Sftp => t!("servers.secure_ssh_port_22"),
            Provider::Smb => t!("servers.smb_subtitle"),
            Provider::Ftp => t!("servers.ftp_ftps_port_21"),
            Provider::WebDav => "HTTPS / HTTP",
            Provider::Service(b) => crate::services::of(b).map_or("WebDAV", |s| s.about()),
        }
    }

    pub fn icon(self) -> &'static Icon {
        match self {
            Provider::GoogleDrive => &crate::icons::PROVIDER_GDRIVE,
            Provider::Mega => &crate::icons::PROVIDER_MEGA,
            Provider::Dropbox => &crate::icons::PROVIDER_DROPBOX,
            Provider::Box => &crate::icons::PROVIDER_BOX,
            Provider::B2 => &crate::icons::PROVIDER_B2,
            Provider::OneDrive => &crate::icons::PROVIDER_ONEDRIVE,
            Provider::Telegram => &crate::icons::PROVIDER_TELEGRAM,
            Provider::S3 => &crate::icons::PROVIDER_S3,
            Provider::Seafile => &crate::icons::PROVIDER_SEAFILE,
            Provider::Nextcloud => &crate::icons::PROVIDER_NEXTCLOUD,
            Provider::OwnCloud => &crate::icons::PROVIDER_OWNCLOUD,
            Provider::Sftp => &crate::icons::PROVIDER_SFTP,
            Provider::Smb => &crate::icons::PROVIDER_SMB,
            Provider::Ftp => &crate::icons::PROVIDER_FTP,
            Provider::Service(Brand::Koofr) => &crate::icons::PROVIDER_KOOFR,
            Provider::Service(Brand::MailRu) => &crate::icons::PROVIDER_MAILRU,
            Provider::Service(Brand::Yandex) => &crate::icons::PROVIDER_YANDEX,
            Provider::Service(Brand::Onlime) => &crate::icons::PROVIDER_ONLIME,
            // The others' brand files don't allow it without asking (see `icons.rs`).
            Provider::WebDav | Provider::Service(_) => &crate::icons::PROVIDER_WEBDAV,
        }
    }

    pub fn versions(self) -> &'static [ProviderVariant] {
        match self {
            Provider::OneDrive => &[ProviderVariant::OneDrive, ProviderVariant::OneDriveBusiness, ProviderVariant::OneDriveCustom],
            Provider::GoogleDrive => &[ProviderVariant::GoogleDrive, ProviderVariant::GoogleDriveCustom],
            Provider::Dropbox => &[ProviderVariant::Dropbox, ProviderVariant::DropboxCustom],
            Provider::Box => &[ProviderVariant::Box, ProviderVariant::BoxCustom],
            Provider::B2 => &[ProviderVariant::B2],
            Provider::Mega => &[ProviderVariant::Mega],
            Provider::Telegram => &[ProviderVariant::Telegram],
            Provider::S3 => &[
                ProviderVariant::S3Aws,
                ProviderVariant::S3Wasabi,
                ProviderVariant::S3IdriveE2,
                ProviderVariant::S3CloudflareR2,
                ProviderVariant::S3AlibabaOss,
                ProviderVariant::S3FlexibleEngine,
                ProviderVariant::S3Custom,
            ],
            Provider::Seafile => &[ProviderVariant::Seafile],
            Provider::Nextcloud => &[ProviderVariant::Nextcloud],
            Provider::OwnCloud => &[ProviderVariant::OwnCloud],
            Provider::Sftp => &[ProviderVariant::Sftp],
            Provider::Smb => &[ProviderVariant::Smb],
            Provider::Ftp => &[ProviderVariant::Ftps, ProviderVariant::Ftp],
            Provider::WebDav => &[ProviderVariant::WebDav, ProviderVariant::WebDavHttp],
            // Each service is its own single version: the variants are made, not listed.
            Provider::Service(_) => &[],
        }
    }

    pub fn versions_in(self, category: Category, query: &str) -> Vec<ProviderVariant> {
        if let Provider::Service(b) = self {
            let v = ProviderVariant::Service(b);
            return if v.in_category(category) && v.matches_query(query) { vec![v] } else { Vec::new() };
        }
        self.versions().iter().copied().filter(|v| v.in_category(category) && v.matches_query(query)).collect()
    }

    pub(crate) fn matches_word(self, w: &str) -> bool {
        let keywords = match self {
            Provider::GoogleDrive => "google drive gdrive nuvem workspace oauth gmail cloud custom client id",
            Provider::Mega => "mega mega.nz nuvem cloud criptografia encrypted 2fa",
            Provider::Dropbox => "dropbox nuvem cloud oauth time equipe team business app key",
            Provider::Box => "box box.com nuvem cloud oauth empresa business personal pessoal client id",
            Provider::B2 => "backblaze b2 bucket s3 nuvem cloud objetos object storage chave key",
            Provider::OneDrive => "onedrive one drive microsoft office 365 sharepoint nuvem cloud oauth business empresa empresarial trabalho escola work school pessoal personal entra",
            Provider::Telegram => "telegram canal channel mensagens messages nuvem cloud ilimitado unlimited mtproto",
            Provider::S3 => "s3 aws amazon wasabi idrive e2 cloudflare r2 alibaba oss flexible engine minio ceph object storage bucket endpoint",
            Provider::Seafile => "seafile cfile nuvem cloud biblioteca library criptografada encrypted 2fa api self-hosted nas",
            Provider::Nextcloud => "nextcloud webdav dav https nas nuvem cloud",
            Provider::OwnCloud => "owncloud webdav dav https nas nuvem cloud",
            Provider::Sftp => "sftp ssh servidor linux nas chave 22 server key secure",
            Provider::Smb => "smb samba cifs windows nas servidor server rede network pasta compartilhada compartilhamento shared folder share synology qnap truenas 445",
            Provider::Ftp => "ftp ftps tls ssl servidor nas 21 990 server",
            Provider::WebDav => "webdav dav davs http https servidor nas server",
            Provider::Service(b) => crate::services::of(b).map_or("webdav", |s| s.keywords),
        };
        self.label().to_lowercase().contains(w) || self.subtitle().to_lowercase().contains(w) || keywords.contains(w)
    }

    pub fn default_protocol(self) -> Protocol {
        match self {
            Provider::GoogleDrive | Provider::Sftp => Protocol::Sftp,
            Provider::Smb => Protocol::Smb,
            Provider::Mega => Protocol::Mega,
            Provider::Dropbox => Protocol::Dropbox,
            Provider::Box => Protocol::Box,
            Provider::B2 => Protocol::B2,
            Provider::OneDrive => Protocol::OneDrive,
            Provider::Telegram => Protocol::Telegram,
            Provider::S3 => Protocol::S3,
            Provider::Seafile => Protocol::Seafile,
            Provider::Ftp => Protocol::Ftp,
            Provider::Nextcloud | Provider::OwnCloud | Provider::WebDav | Provider::Service(_) => Protocol::Davs,
        }
    }

    pub fn brand(self) -> Option<Brand> {
        match self {
            Provider::Nextcloud => Some(Brand::Nextcloud),
            Provider::OwnCloud => Some(Brand::OwnCloud),
            Provider::Service(b) => Some(b),
            _ => None,
        }
    }

    pub fn server_icon(server: &Server) -> &'static Icon {
        if server.is_s3() {
            return crate::s3::preset_icon(server.brand.and_then(Brand::s3_preset).unwrap_or(openexplorer_s3::Preset::Custom));
        }
        if server.protocol == Protocol::Crypt {
            return server.base.as_deref().map_or(&crate::icons::PROVIDER_WEBDAV, Provider::server_icon);
        }
        Provider::of_server(server).icon()
    }

    pub fn of_server(server: &Server) -> Provider {
        match (server.brand, server.protocol) {
            (Some(Brand::Nextcloud), _) => Provider::Nextcloud,
            (Some(Brand::OwnCloud), _) => Provider::OwnCloud,
            (Some(b), Protocol::Dav | Protocol::Davs) if b.s3_preset().is_none() => Provider::Service(b),
            (_, Protocol::Sftp) => Provider::Sftp,
            (_, Protocol::Smb) => Provider::Smb,
            (_, Protocol::Ftp | Protocol::Ftps) => Provider::Ftp,
            (_, Protocol::Dav | Protocol::Davs) => Provider::WebDav,
            (_, Protocol::Mega) => Provider::Mega,
            (_, Protocol::Dropbox) => Provider::Dropbox,
            (_, Protocol::Box) => Provider::Box,
            (_, Protocol::B2) => Provider::B2,
            (_, Protocol::OneDrive) => Provider::OneDrive,
            (_, Protocol::Telegram) => Provider::Telegram,
            (_, Protocol::S3) => Provider::S3,
            (_, Protocol::Seafile) => Provider::Seafile,
            // The provider of the place it's kept; a plain server's once that's gone.
            (_, Protocol::Crypt) => server.base.as_deref().map_or(Provider::WebDav, Provider::of_server),
        }
    }

    pub fn of_protocol(protocol: Protocol) -> Provider {
        match protocol {
            Protocol::Sftp => Provider::Sftp,
            Protocol::Smb => Provider::Smb,
            Protocol::Ftp | Protocol::Ftps => Provider::Ftp,
            Protocol::Dav | Protocol::Davs => Provider::WebDav,
            Protocol::Mega => Provider::Mega,
            Protocol::Dropbox => Provider::Dropbox,
            Protocol::Box => Provider::Box,
            Protocol::B2 => Provider::B2,
            Protocol::OneDrive => Provider::OneDrive,
            Protocol::Telegram => Provider::Telegram,
            Protocol::S3 => Provider::S3,
            Protocol::Seafile => Provider::Seafile,
            // No address names an encrypted folder (`Protocol::from_scheme`).
            Protocol::Crypt => Provider::WebDav,
        }
    }
}

/// Which view of the unified account dialog is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Step 1: The categorized grid of cloud and server providers.
    Pick,
    /// Step 2: Provider-specific OAuth or credentials form.
    Configure,
}

/// The unified "Registrar conta" window state (or Editar conta/servidor, with `editing`).
pub struct Form {
    pub step: Step,
    pub category: Category,
    pub filter: TextEdit,
    /// Popular provider card whose multi-version dropdown popover is currently open.
    pub open_group: Option<Provider>,
    /// The form's open tip (its instructions behind an (i)), if any.
    pub tip: Option<crate::tips::Tip>,
    pub provider: Provider,
    /// Display title of the chosen variant when applicable (e.g. "OneDrive For Business").
    pub variant_label: Option<&'static str>,
    /// OneDrive sign-in tenant override ("consumers" for personal, "organizations" for work/school).
    pub onedrive_tenant: Option<&'static str>,
    /// The id of the server being changed.
    pub editing: Option<String>,
    pub protocol: Protocol,
    pub name: TextEdit,
    pub host: TextEdit,
    pub port: TextEdit,
    pub user: TextEdit,
    pub password: TextEdit,
    pub reveal_password: bool,
    /// MEGA: the authenticator's code, shown once the account turns out to ask for one.
    pub code: TextEdit,
    pub needs_code: bool,
    pub folder: TextEdit,
    pub key: TextEdit,
    /// Conexões simultâneas; empty for the usual number.
    pub connections: TextEdit,
    /// Google Drive / OneDrive / Dropbox custom OAuth client configuration.
    pub custom_oauth: bool,
    pub client_id: TextEdit,
    pub client_secret: TextEdit,
    pub reveal_secret: bool,
    /// The fingerprint of the certificate the user trusts for this server (FTPS, https), and the
    /// `(host, port)` pair it was trusted for so changing host/port never carries it over.
    pub trusted: Option<String>,
    pub trusted_for: Option<(String, u16)>,
    /// A certificate the last check turned down, waiting for the user to trust it or not.
    pub untrusted: Option<Rejected>,
    /// Brief "Copied" confirmation state for the certificate fingerprint copy button.
    pub cert_copy: rune_kit::CopyButtonState,
    pub error: Option<String>,
    /// The connection check under way, by number.
    pub checking: Option<u64>,
    /// Telegram: where its login in steps stands.
    pub telegram: crate::telegram::Stage,
    /// S3-compatible provider preset, region, optional bucket, URL style, and dropdown state.
    pub s3_preset: openexplorer_s3::Preset,
    pub s3_region: TextEdit,
    pub s3_bucket: TextEdit,
    pub s3_path_style: bool,
    pub s3_preset_open: bool,
}

impl Form {
    pub fn icon(&self) -> &'static Icon {
        if self.provider == Provider::S3 {
            crate::s3::preset_icon(self.s3_preset)
        } else {
            self.provider.icon()
        }
    }

    /// Starts on the unified provider catalog (`Step::Pick`), with the search bar ready.
    pub fn new() -> Form {
        let blank = || TextEdit::new("");
        let mut filter = blank();
        filter.focused = true;
        Form {
            step: Step::Pick,
            category: Category::All,
            filter,
            open_group: None,
            tip: None,
            provider: Provider::Sftp,
            variant_label: None,
            onedrive_tenant: None,
            editing: None,
            protocol: Protocol::Sftp,
            name: blank(),
            host: blank(),
            port: blank(),
            user: blank(),
            password: TextEdit::new("").secure(),
            reveal_password: false,
            code: blank(),
            needs_code: false,
            folder: blank(),
            key: blank(),
            connections: blank(),
            custom_oauth: false,
            client_id: blank(),
            client_secret: TextEdit::new("").secure(),
            reveal_secret: false,
            trusted: None,
            trusted_for: None,
            untrusted: None,
            cert_copy: rune_kit::CopyButtonState::new(),
            error: None,
            checking: None,
            telegram: Default::default(),
            s3_preset: openexplorer_s3::Preset::Aws,
            s3_region: TextEdit::new(openexplorer_s3::Preset::Aws.default_region()),
            s3_bucket: blank(),
            s3_path_style: openexplorer_s3::Preset::Aws.default_path_style(),
            s3_preset_open: false,
        }
    }

    /// Opens directly on `provider`'s configuration step.
    pub fn for_provider(provider: Provider) -> Form {
        let mut f = Form::new();
        f.filter.focused = false;
        f.apply_provider(provider);
        f
    }

    /// Opens directly on `variant`'s configuration step.
    pub fn for_variant(variant: ProviderVariant) -> Form {
        let mut f = Form::new();
        f.filter.focused = false;
        f.apply_variant(variant);
        f
    }

    pub fn apply_variant(&mut self, variant: ProviderVariant) {
        self.open_group = None;
        self.apply_provider(variant.provider());
        self.variant_label = Some(variant.label());
        let set_custom_oauth = |f: &mut Form, on: bool| {
            f.custom_oauth = on;
            f.client_id.focused = on;
        };
        match variant {
            ProviderVariant::GoogleDrive => set_custom_oauth(self, openexplorer_gdrive::ClientConfig::load().is_err()),
            ProviderVariant::Dropbox => set_custom_oauth(self, openexplorer_dropbox::AppConfig::load().is_err()),
            ProviderVariant::Box => set_custom_oauth(self, openexplorer_box::ClientConfig::load().is_err()),
            ProviderVariant::OneDrive | ProviderVariant::OneDriveBusiness => {
                self.onedrive_tenant = Some(if variant == ProviderVariant::OneDrive { "consumers" } else { "organizations" });
                set_custom_oauth(self, openexplorer_onedrive::ClientConfig::load().is_err());
            }
            ProviderVariant::GoogleDriveCustom | ProviderVariant::DropboxCustom | ProviderVariant::BoxCustom | ProviderVariant::OneDriveCustom => {
                if variant == ProviderVariant::OneDriveCustom {
                    self.onedrive_tenant = None;
                }
                set_custom_oauth(self, true);
            }
            ProviderVariant::Ftps => self.protocol = Protocol::Ftps,
            ProviderVariant::Ftp => self.protocol = Protocol::Ftp,
            ProviderVariant::WebDav => self.protocol = Protocol::Davs,
            ProviderVariant::WebDavHttp => self.protocol = Protocol::Dav,
            ProviderVariant::S3Aws => self.set_s3_preset(openexplorer_s3::Preset::Aws),
            ProviderVariant::S3Wasabi => self.set_s3_preset(openexplorer_s3::Preset::Wasabi),
            ProviderVariant::S3IdriveE2 => self.set_s3_preset(openexplorer_s3::Preset::IdriveE2),
            ProviderVariant::S3CloudflareR2 => self.set_s3_preset(openexplorer_s3::Preset::CloudflareR2),
            ProviderVariant::S3AlibabaOss => self.set_s3_preset(openexplorer_s3::Preset::AlibabaOss),
            ProviderVariant::S3FlexibleEngine => self.set_s3_preset(openexplorer_s3::Preset::FlexibleEngine),
            ProviderVariant::S3Custom => self.set_s3_preset(openexplorer_s3::Preset::Custom),
            ProviderVariant::B2 | ProviderVariant::Mega | ProviderVariant::Telegram | ProviderVariant::Seafile | ProviderVariant::Nextcloud | ProviderVariant::OwnCloud | ProviderVariant::Sftp | ProviderVariant::Smb | ProviderVariant::Service(_) => {}
        }
    }

    fn set_s3_preset(&mut self, preset: openexplorer_s3::Preset) {
        if self.s3_preset != preset && self.editing.is_none() {
            self.host = TextEdit::new("");
        }
        self.s3_preset = preset;
        self.s3_region = TextEdit::new(preset.default_region());
        self.s3_path_style = preset.default_path_style();
        self.s3_preset_open = false;
        self.variant_label = Some(preset.label());
        if preset.endpoint_required() {
            self.host.focused = true;
            self.user.focused = false;
        } else {
            self.host.focused = false;
            self.user.focused = true;
        }
    }

    pub fn apply_provider(&mut self, provider: Provider) {
        let changed_provider = self.provider != provider;
        self.open_group = None;
        self.step = Step::Configure;
        self.provider = provider;
        self.variant_label = None;
        self.onedrive_tenant = None;
        self.protocol = provider.default_protocol();
        self.error = None;
        self.untrusted = None;
        self.trusted = None;
        self.trusted_for = None;
        self.filter.focused = false;
        if changed_provider && self.editing.is_none() {
            self.port = TextEdit::new("");
            self.folder = TextEdit::new("");
        }
        if provider == Provider::B2 {
            self.host = TextEdit::new("backblazeb2.com");
            self.user.focused = true;
            return;
        }
        if provider == Provider::Mega {
            self.host = TextEdit::new("mega.nz");
            self.user.focused = true;
            self.needs_code = false;
            self.code = TextEdit::new("");
            return;
        }
        if provider == Provider::Dropbox {
            self.host = TextEdit::new("dropbox.com");
            self.client_id = TextEdit::new("");
            self.custom_oauth = openexplorer_dropbox::AppConfig::load().is_err();
            self.client_id.focused = self.custom_oauth;
            return;
        }
        if provider == Provider::OneDrive {
            return crate::onedrive::prepare(self);
        }
        if provider == Provider::Box {
            return crate::box_cloud::prepare(self);
        }
        if provider == Provider::Telegram {
            return crate::telegram::prepare(self);
        }
        if provider == Provider::S3 {
            if changed_provider && self.editing.is_none() {
                self.host = TextEdit::new("");
                self.s3_bucket = TextEdit::new("");
            }
            self.set_s3_preset(self.s3_preset);
            return;
        }
        if provider == Provider::Seafile {
            if changed_provider && self.editing.is_none() {
                self.host = TextEdit::new("");
            }
            self.host.focused = true;
            self.needs_code = false;
            self.code = TextEdit::new("");
            return;
        }
        if let Provider::Service(b) = provider
            && let Some(svc) = crate::services::of(b)
        {
            use crate::services::Host;
            if self.editing.is_none() {
                self.host = TextEdit::new(match svc.host {
                    Host::Fixed(h) => h,
                    Host::Part { .. } | Host::FromUser(_) | Host::Pasted { .. } => "",
                });
            }
            match svc.host {
                Host::Part { .. } | Host::Pasted { .. } => self.host.focused = true,
                Host::Fixed(_) | Host::FromUser(_) => self.user.focused = true,
            }
            return;
        }
        if provider == Provider::GoogleDrive {
            let missing = openexplorer_gdrive::ClientConfig::load().is_err();
            self.custom_oauth = missing;
            if missing {
                self.client_id.focused = true;
            }
        } else {
            self.sync_host_scheme();
            self.host.focused = true;
        }
    }

    /// Synchronizes `self.protocol` when `self.host` starts with an explicit URL scheme.
    pub fn sync_host_scheme(&mut self) {
        let h = self.host.text.trim();
        if h.contains("://")
            && let Some(a) = parse_address(h)
        {
            self.protocol = a.protocol;
            if self.editing.is_none() && !matches!(self.provider, Provider::Nextcloud | Provider::OwnCloud | Provider::Service(_)) {
                self.provider = detect_provider(&a);
            }
        }
    }

    /// Popular cards matching both the selected category tab and search text.
    pub fn visible_popular(&self) -> Vec<(Provider, Vec<ProviderVariant>)> {
        Provider::POPULAR
            .into_iter()
            .filter_map(|p| {
                let versions = p.versions_in(self.category, &self.filter.text);
                (!versions.is_empty()).then_some((p, versions))
            })
            .collect()
    }

    /// Providers matching both the selected category tab and search text (tests only: the
    /// picker shows `visible_variants`).
    #[cfg(test)]
    pub fn visible_providers(&self) -> Vec<Provider> {
        Provider::all().into_iter().filter(|p| !p.versions_in(self.category, &self.filter.text).is_empty()).collect()
    }

    /// Individual variants matching both the selected category tab and search text, sorted A–Z.
    pub fn visible_variants(&self) -> Vec<ProviderVariant> {
        ProviderVariant::all_az().into_iter().filter(|v| v.in_category(self.category) && v.matches_query(&self.filter.text)).collect()
    }

    /// The form filled with `server`, to change it; the password stays as stored unless typed.
    pub fn of(server: &Server) -> Form {
        let provider = Provider::of_server(server);
        let mut f = Form::for_provider(provider);
        f.editing = Some(server.id.clone());
        f.protocol = server.protocol;
        f.name = TextEdit::new(server.name.clone());
        f.host = TextEdit::new(server.host.clone());
        // A service whose server isn't shown takes the focus on the user name instead.
        let host_shown = !matches!(provider, Provider::Service(b)
            if crate::services::of(b).is_some_and(|s| matches!(s.host, crate::services::Host::Fixed(_) | crate::services::Host::FromUser(_))));
        f.host.focused = host_shown;
        if server.port != server.protocol.default_port() {
            f.port = TextEdit::new(server.port.to_string());
        }
        f.user = TextEdit::new(server.user.clone());
        f.user.focused = !host_shown;
        f.folder = TextEdit::new(server.root.clone());
        f.key = TextEdit::new(server.key.clone().unwrap_or_default());
        if server.connections != remote::USUAL_CONNECTIONS {
            f.connections = TextEdit::new(server.connections.to_string());
        }
        f.trusted = server.cert.clone();
        f.trusted_for = server.cert.as_ref().map(|_| (server.host.clone(), server.port));
        f
    }

    /// The form filled with what an address typed says (`sftp://ana@nas:2222/home`).
    pub fn of_address(a: &Address) -> Form {
        let provider = detect_provider(a);
        let mut f = Form::for_provider(provider);
        f.protocol = a.protocol;
        f.host = TextEdit::new(a.host.clone());
        f.host.focused = true;
        if let Some(port) = a.port {
            f.port = TextEdit::new(port.to_string());
        }
        f.user = TextEdit::new(a.user.clone());
        if let Some(p) = &a.password {
            f.password = TextEdit::new(p.clone()).secure();
        }
        // The MEGA step shows no host: the e-mail came with the address, the password is next.
        if provider == Provider::Mega {
            f.host.focused = false;
            f.user.focused = false;
            f.password.focused = true;
        }
        // Nextcloud and ownCloud serve WebDAV under `/remote.php/…`: an install's own address
        // (`https://host/nextcloud` or a copied `/index.php/apps/files/` URL) gets it normalized.
        if matches!(provider, Provider::Nextcloud | Provider::OwnCloud) {
            f.folder = TextEdit::new(branded_webdav_root(&a.path));
        } else if a.path != "/" {
            f.folder = TextEdit::new(a.path.clone());
        }
        f
    }

    /// What the Servidor field stands for: as typed, or, for a ready-made service, its server
    /// made from the part typed (see [`crate::services::Service::host_for`]).
    fn host_text(&self) -> String {
        match self.provider {
            Provider::Service(b) if let Some(svc) = crate::services::of(b) => svc.host_for(&self.host.text, &self.user.text),
            _ => self.host.text.trim().to_string(),
        }
    }

    /// Effective protocol, honoring an explicit URL scheme typed in `Servidor` (`ftps://`, `http://`, etc.).
    pub fn effective_protocol(&self) -> Protocol {
        let h = self.host_text();
        let h = h.as_str();
        if h.contains("://")
            && let Some(a) = parse_address(h)
        {
            return a.protocol;
        }
        self.protocol
    }

    /// Parses the `Servidor` field as either a pasted `scheme://…` address or an unschemed
    /// `host[:port]` string, returning the protocol, host, any URL port, and the full pasted
    /// address if one was given.
    fn parse_host_input(&self) -> Result<(Protocol, String, Option<u16>, Option<Address>), String> {
        let raw_host = self.host_text();
        let raw_host = raw_host.as_str();
        if raw_host.contains("://") {
            let Some(a) = parse_address(raw_host) else {
                return Err(t!("servers.invalid_address_use_the_form").into());
            };
            let (protocol, host, port) = (a.protocol, a.host.clone(), a.port);
            Ok((protocol, host, port, Some(a)))
        } else if self.protocol == Protocol::Smb && raw_host.contains(['/', '\\']) {
            // As Windows writes a shared folder: `\\nas\Photos`.
            let unc = raw_host.replace('\\', "/");
            let (server, folder) = unc.trim_start_matches('/').split_once('/').unwrap_or((unc.trim_start_matches('/'), ""));
            let (host, port) = split_host_port(server)?;
            let a = Address { protocol: Protocol::Smb, user: String::new(), password: None, host: host.clone(), port, path: format!("/{folder}") };
            Ok((Protocol::Smb, host, port, Some(a)))
        } else {
            let (host, port) = split_host_port(raw_host)?;
            Ok((self.protocol, host, port, None))
        }
    }

    fn resolve_port(&self, protocol: Protocol, url_port: Option<u16>) -> Result<u16, String> {
        match (self.port.text.trim(), url_port) {
            ("", Some(p)) => Ok(p),
            ("", None) => Ok(protocol.default_port()),
            (t, _) => t.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(|| t!("servers.the_port_is_a_number").into()),
        }
    }

    /// Current `(host, port)` target parsed from the form, used to scope trusted TLS fingerprints.
    pub fn target_endpoint(&self) -> Option<(String, u16, Protocol)> {
        let (protocol, host, url_port, _) = self.parse_host_input().ok()?;
        if host.is_empty() {
            return None;
        }
        let port = self.resolve_port(protocol, url_port).ok()?;
        Some((host, port, protocol))
    }

    /// Returns the trusted certificate fingerprint only when it applies to the current host, port and TLS protocol.
    pub fn active_trusted(&self) -> Option<&str> {
        let fp = self.trusted.as_deref()?;
        let (host, port, protocol) = self.target_endpoint()?;
        if !matches!(protocol, Protocol::Ftps | Protocol::Davs) {
            return None;
        }
        match &self.trusted_for {
            Some((th, tp)) if !th.eq_ignore_ascii_case(&host) || *tp != port => None,
            _ => Some(fp),
        }
    }

    /// The server the form describes, and the password a pasted address held; or what's
    /// missing.
    pub(super) fn server(&self, s: &State) -> Result<(Server, Option<String>), String> {
        let service = match self.provider {
            Provider::Service(b) => crate::services::of(b),
            _ => None,
        };
        let mut user = self.user.text.trim().to_string();
        let explicit_folder = !self.folder.text.trim().is_empty();
        let mut root = self.folder.text.trim().to_string();
        let mut pasted = None;
        let mut pasted_path = None;
        // A whole address pasted in the Servidor field fills the rest; an unschemed `host:port` splits cleanly.
        let (protocol, host, parsed_port, pasted_addr) = self.parse_host_input()?;
        if let Some(a) = pasted_addr {
            if user.is_empty() {
                user = a.user;
            }
            if !explicit_folder && a.path != "/" {
                pasted_path = Some(a.path);
            }
            pasted = a.password;
        }
        // After the address, whose user name fills an empty one.
        if service.is_some_and(|s| s.lowercase_user) {
            user = user.to_lowercase();
        }
        if host.is_empty() {
            use crate::services::Host;
            // A service's server comes from the field it shows, under that field's name.
            let field = match service.map(|s| (s, s.host)) {
                Some((s, Host::FromUser(_))) => Some(s.user_label()),
                Some((_, Host::Part { label, .. })) => Some(openexplorer_i18n::text(label)),
                Some((_, Host::Pasted { .. })) => Some(t!("common.webdav_address")),
                Some((_, Host::Fixed(_))) | None => None,
            };
            return Err(match field {
                Some(field) => tr!("servers.fill_in_field", field),
                None => t!("servers.type_the_servers_address").into(),
            });
        }
        if host.contains('/') || host.contains(' ') {
            return Err(t!("servers.the_server_is_just_the").into());
        }
        // Nextcloud and ownCloud speak WebDAV under `/remote.php/webdav` (which maps to the
        // authenticated user's root even when logging in by e-mail), unless a full `/remote.php/…`
        // URL was pasted or a custom initial folder was typed.
        if !explicit_folder {
            if matches!(self.provider, Provider::Nextcloud | Provider::OwnCloud) && matches!(protocol, Protocol::Dav | Protocol::Davs) {
                root = branded_webdav_root(pasted_path.as_deref().unwrap_or("/"));
            } else if let Some(p) = pasted_path {
                root = p;
            } else if let Some(svc) = service {
                root = svc.root.to_string();
            }
        }
        let port = self.resolve_port(protocol, parsed_port)?;
        if protocol == Protocol::Smb {
            root = root.replace('\\', "/").trim_matches('/').to_string();
            if root.is_empty() {
                return Err(t!("remote.say_which_shared_folder").into());
            }
        }
        if !root.is_empty() && !root.starts_with('/') {
            root.insert(0, '/');
        }
        let brand = self.provider.brand().filter(|_| matches!(protocol, Protocol::Dav | Protocol::Davs));
        let name = match self.name.text.trim() {
            "" => match brand {
                Some(Brand::Nextcloud) => format!("Nextcloud ({host})"),
                Some(Brand::OwnCloud) => format!("ownCloud ({host})"),
                Some(_) if let Some(svc) = service => if user.is_empty() { svc.name.to_string() } else { format!("{} ({user})", svc.name) },
                // One server often shares several folders, each added on its own.
                None if protocol == Protocol::Smb => format!("{} ({host})", root.rsplit('/').next().unwrap_or_default()),
                Some(_) | None => host.clone(),
            },
            n => n.to_string(),
        };
        let key = match self.key.text.trim() {
            "" => None,
            k if protocol == Protocol::Sftp => Some(k.trim_matches('"').to_string()),
            _ => None,
        };
        if let Some(k) = &key
            && !Path::new(k).is_file()
        {
            return Err(tr!("servers.the_key_key_doesnt_exist", key = k));
        }
        let connections = match self.connections.text.trim() {
            "" => remote::USUAL_CONNECTIONS,
            t => t.parse::<u8>().ok().filter(|n| (1..=remote::MOST_CONNECTIONS).contains(n)).ok_or(tr!("servers.simultaneous_connections_is_a_number", most = remote::MOST_CONNECTIONS))?,
        };
        // A certificate trusted applies only to the exact `(host, port)` over TLS.
        let cert = self.trusted.clone().filter(|_| {
            matches!(protocol, Protocol::Ftps | Protocol::Davs)
                && self.trusted_for.as_ref().is_none_or(|(th, tp)| th.eq_ignore_ascii_case(&host) && *tp == port)
        });
        let id = self.editing.clone().unwrap_or_else(remote::store::new_id);
        // The host key seen before stays, unless the server is another one now.
        let host_key = self.editing.as_ref().and_then(|id| s.servers.list.iter().find(|sv| sv.id == *id)).filter(|old| old.host == host && old.port == port && old.protocol == protocol).and_then(|old| old.host_key.clone());
        Ok((Server { id, name, protocol, brand, host, port, user, root, key, host_key, cert, connections, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None }, pasted))
    }
}

/// Detects Nextcloud or ownCloud from a pasted WebDAV URL's hostname or top-level install path
/// (without false-matching deep folder names like `/backups/nextcloud`).
fn detect_provider(a: &Address) -> Provider {
    if matches!(a.protocol, Protocol::Dav | Protocol::Davs) {
        let h = a.host.to_lowercase();
        let p = a.path.to_lowercase();
        let first_seg = p.trim_start_matches('/').split('/').next().unwrap_or("");
        if h.contains("nextcloud") || first_seg == "nextcloud" || p.contains("/nextcloud/remote.php") {
            return Provider::Nextcloud;
        }
        if h.contains("owncloud") || first_seg == "owncloud" || p.contains("/owncloud/remote.php") {
            return Provider::OwnCloud;
        }
    }
    Provider::of_protocol(a.protocol)
}

/// Normalizes a Nextcloud or ownCloud path into its WebDAV endpoint, handling root/subfolder
/// installs, bare `/remote.php`, and copied browser UI URLs (`/index.php/apps/files/…`).
fn branded_webdav_root(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        return "/remote.php/webdav".into();
    }
    if let Some((prefix, after)) = trimmed.split_once("/remote.php") {
        if after.is_empty() {
            return format!("{prefix}/remote.php/webdav");
        }
        if after.starts_with('/') {
            return path.to_string();
        }
    }
    // Strip browser web UI suffixes if the user pasted the URL from their browser tab.
    let base = trimmed
        .split_once("/index.php")
        .map(|(b, _)| b)
        .or_else(|| trimmed.split_once("/apps/").map(|(b, _)| b))
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    format!("{base}/remote.php/webdav")
}

/// Splits an unschemed `host`, `host:port`, `[ipv6]`, or `[ipv6]:port` string.
fn split_host_port(raw: &str) -> Result<(String, Option<u16>), String> {
    if raw.is_empty() {
        return Ok((String::new(), None));
    }
    if let Some(v6) = raw.strip_prefix('[') {
        let Some((h, after)) = v6.split_once(']') else {
            return Err(t!("servers.invalid_ipv6_address_missing_the").into());
        };
        if after.is_empty() {
            return Ok((h.to_string(), None));
        }
        let Some(p_str) = after.strip_prefix(':') else {
            return Err(t!("servers.the_server_is_just_the").into());
        };
        let port = p_str.parse::<u16>().ok().filter(|p| *p > 0).ok_or(openexplorer_i18n::t!("servers.the_port_is_a_number"))?;
        return Ok((h.to_string(), Some(port)));
    }
    // Bare IPv6 address (two or more colons) has no port suffix; single colon is `host:port`.
    let colons = raw.bytes().filter(|&b| b == b':').count();
    if colons == 1
        && let Some((h, p_str)) = raw.split_once(':')
    {
        let port = p_str.parse::<u16>().ok().filter(|p| *p > 0).ok_or(openexplorer_i18n::t!("servers.the_port_is_a_number"))?;
        return Ok((h.to_string(), Some(port)));
    }
    Ok((raw.to_string(), None))
}

/// Adicionar conta: a new catalog, or the account window already open brought to the front with
/// what it holds.
pub fn ask_add(s: &mut State) {
    if s.account_form.is_some() {
        s.show_account_form();
    } else {
        s.open_account_form(Form::new());
    }
}

pub fn ask_edit(s: &mut State, id: &str) {
    if id.starts_with("b2:") {
        s.status = t!("servers.b2_accounts_have_nothing_to").into();
        return;
    }
    if id.starts_with("mega:") || id.starts_with("onedrive:") {
        s.status = t!("servers.mega_and_onedrive_accounts_have").into();
        return;
    }
    if id.starts_with("telegram:") {
        s.status = t!("servers.telegram_accounts_have_nothing_to").into();
        return;
    }
    if id.starts_with("dropbox:") {
        s.status = t!("servers.dropbox_accounts_have_nothing_to").into();
        return;
    }
    if id.starts_with("s3:") {
        s.status = t!("servers.s3_accounts_have_nothing_to").into();
        return;
    }
    if id.starts_with("box:") {
        s.status = t!("servers.box_accounts_have_nothing_to").into();
        return;
    }
    if id.starts_with("seafile:") {
        s.status = t!("servers.seafile_accounts_have_nothing_to").into();
        return;
    }
    if let Some(server) = s.servers.list.iter().find(|sv| sv.id == id).cloned() {
        // The account form would make it a plain server of the place it's kept.
        if server.protocol == Protocol::Crypt {
            s.status = t!("servers.encrypted_folders_have_nothing_to").into();
            return;
        }
        s.open_account_form(Form::of(&server));
    }
}

pub fn toggle_group(s: &mut State, provider: Provider) {
    if let Some(f) = &mut s.account_form {
        let versions = provider.versions_in(f.category, &f.filter.text);
        if versions.len() <= 1 {
            if let Some(&v) = versions.first() {
                f.apply_variant(v);
            } else {
                f.apply_provider(provider);
            }
        } else if f.open_group == Some(provider) {
            f.open_group = None;
        } else {
            f.open_group = Some(provider);
        }
    }
}

pub fn close_group(s: &mut State) {
    if let Some(f) = &mut s.account_form {
        f.open_group = None;
    }
}

pub fn pick_variant(s: &mut State, variant: ProviderVariant) {
    if let Some(f) = &mut s.account_form {
        f.apply_variant(variant);
    }
}

pub fn back_to_pick(s: &mut State) {
    if let Some(f) = &mut s.account_form
        && f.editing.is_none()
        && f.checking.is_none()
    {
        f.step = Step::Pick;
        f.open_group = None;
        f.tip = None;
        f.variant_label = None;
        f.onedrive_tenant = None;
        f.error = None;
        f.untrusted = None;
        f.trusted = None;
        f.trusted_for = None;
        f.s3_preset_open = false;
        f.filter.focused = true;
    }
}

pub fn set_category(s: &mut State, category: Category) {
    if let Some(f) = &mut s.account_form {
        f.category = category;
        f.open_group = None;
    }
}

pub fn clear_filter(s: &mut State) {
    if let Some(f) = &mut s.account_form {
        f.filter = TextEdit::new("");
        f.filter.focused = true;
        f.open_group = None;
    }
}

/// Pressing Enter in the search box of Step 1: opens a pasted `scheme://…` address at once,
/// or picks the first matching variant.
pub fn submit_filter(s: &mut State) {
    let Some(f) = &mut s.account_form else { return };
    let typed = f.filter.text.trim().trim_matches('"').to_string();
    if !typed.is_empty()
        && let Some(a) = parse_address(&typed)
    {
        **f = Form::of_address(&a);
        return;
    }
    if let Some(&first) = f.visible_variants().first() {
        f.apply_variant(first);
    }
}

/// Toggles SSL/TLS on FTP (`Ftp` ↔ `Ftps`) or WebDAV (`Dav` ↔ `Davs`), keeping any explicit URL
/// scheme in `Servidor` in sync so `submit` never silently reverts to plaintext.
pub fn toggle_tls(s: &mut State) {
    if let Some(f) = &mut s.account_form {
        f.protocol = match f.effective_protocol() {
            Protocol::Ftp => Protocol::Ftps,
            Protocol::Ftps => Protocol::Ftp,
            Protocol::Dav => Protocol::Davs,
            Protocol::Davs => Protocol::Dav,
            p @ (Protocol::Sftp | Protocol::Smb | Protocol::Mega | Protocol::Dropbox | Protocol::B2 | Protocol::Box | Protocol::OneDrive | Protocol::Telegram | Protocol::S3 | Protocol::Seafile | Protocol::Crypt) => p,
        };
        let trimmed = f.host.text.trim_start();
        if let Some((scheme, rest)) = trimmed.split_once("://") {
            let new_scheme = match (scheme.to_ascii_lowercase().as_str(), f.protocol) {
                ("ftp" | "ftps" | "ftpes", Protocol::Ftps) => Some("ftps"),
                ("ftp" | "ftps" | "ftpes", Protocol::Ftp) => Some("ftp"),
                ("http" | "https", Protocol::Davs) => Some("https"),
                ("http" | "https", Protocol::Dav) => Some("http"),
                ("dav" | "davs", Protocol::Davs) => Some("davs"),
                ("dav" | "davs", Protocol::Dav) => Some("dav"),
                ("webdav" | "webdavs", Protocol::Davs) => Some("webdavs"),
                ("webdav" | "webdavs", Protocol::Dav) => Some("webdav"),
                _ => None,
            };
            if let Some(ns) = new_scheme {
                f.host = TextEdit::new(format!("{ns}://{rest}"));
            }
        }
    }
}

/// Connects a Google Drive account from the account window, saving custom OAuth credentials
/// first if typed or pasted.
pub fn submit_google(s: &mut State, tx: &mut Tx) {
    let cfg = {
        let Some(f) = &mut s.account_form else { return };
        f.error = None;
        let id = f.client_id.text.trim().trim_start_matches('\u{feff}');
        let secret = f.client_secret.text.trim().trim_start_matches('\u{feff}');
        if f.custom_oauth || !id.is_empty() || !secret.is_empty() {
            let parsed = if id.starts_with('{') {
                openexplorer_gdrive::ClientConfig::parse(id)
            } else if secret.starts_with('{') {
                openexplorer_gdrive::ClientConfig::parse(secret)
            } else if id.is_empty() || secret.is_empty() {
                Err(t!("servers.enter_the_client_id_and").into())
            } else {
                Ok(openexplorer_gdrive::ClientConfig { client_id: id.to_string(), client_secret: secret.to_string() })
            };
            let cfg = match parsed {
                Ok(c) => c,
                Err(e) => {
                    f.error = Some(e);
                    return;
                }
            };
            if let Err(e) = cfg.save() {
                f.error = Some(e);
                return;
            }
            cfg
        } else {
            match openexplorer_gdrive::ClientConfig::load() {
                Ok(c) => c,
                Err(e) => {
                    f.custom_oauth = true;
                    f.error = Some(e);
                    return;
                }
            }
        }
    };
    match crate::connect_with(s, s.active, cfg, tx) {
        Ok(()) => {
            s.close_account_form();
            s.notify_main();
        }
        Err(e) => {
            if let Some(f) = &mut s.account_form {
                f.error = Some(e);
            }
        }
    }
}

/// Conectar / Salvar in the account window: checks the login on a thread; the server is kept once it worked.
pub fn submit(s: &mut State) {
    let Some(form) = &s.account_form else { return };
    if form.checking.is_some() {
        return;
    }
    let (server, pasted) = match form.server(s) {
        Ok(found) => found,
        Err(e) => {
            if let Some(f) = &mut s.account_form {
                f.error = Some(e);
            }
            return;
        }
    };
    // The Senha field, else a password the pasted address held.
    let typed = if form.password.text.is_empty() { pasted.unwrap_or_default() } else { form.password.text.clone() };
    // Changing a server without typing the password keeps the one stored.
    let secret = match (&form.editing, typed.is_empty()) {
        (Some(id), true) => remote::store::secret(id),
        _ => Some(typed.clone()),
    };
    let keep = if form.editing.is_some() && typed.is_empty() { None } else { Some(typed) };
    s.servers.attempts += 1;
    let attempt = s.servers.attempts;
    if let Some(f) = &mut s.account_form {
        f.checking = Some(attempt);
        f.error = None;
        f.untrusted = None;
    }
    background(s, move |emit| {
        let tried = format!("{}{}", server.address(), server.root);
        let checked = catch_panic(t!("servers.connect_to_the_server"), || {
            let mut server = server;
            Ok(remote::probe(&mut server, secret.as_deref()).map(|_| server))
        });
        // Where it went, never the password: a refusal says little without it.
        if let Ok(Err(Refusal::Failed(e))) = &checked {
            openexplorer_gdrive::log(&format!("falha ao conectar {tried}: {e}"));
        }
        let result = checked.unwrap_or_else(|e| Err(Refusal::Failed(e)));
        emit(Msg::ServerChecked { attempt, result, secret: keep });
    });
}

/// Confiar e salvar: trusts the certificate the check turned down, by its fingerprint, and
/// checks again.
pub fn trust(s: &mut State) {
    let Some(f) = &mut s.account_form else { return };
    if f.checking.is_some() {
        return;
    }
    let Some(r) = f.untrusted.take() else { return };
    f.trusted_for = f.target_endpoint().map(|(h, p, _)| (h, p));
    f.trusted = Some(r.fingerprint);
    submit(s);
}

/// The add window's connection check ended: the server is saved and opens in the active pane,
/// or the window says what went wrong.
pub fn checked(s: &mut State, attempt: u64, result: Result<Server, Refusal>, secret: Option<String>) {
    let Some(form) = &mut s.account_form else { return };
    if form.checking != Some(attempt) {
        return;
    }
    form.checking = None;
    let server = match result {
        Ok(sv) => sv,
        // The dialog shows the certificate and asks whether to trust it.
        Err(Refusal::Untrusted(r)) => {
            form.untrusted = Some(r);
            s.notify_account();
            return;
        }
        Err(Refusal::Failed(e)) => {
            form.error = Some(e);
            s.notify_account();
            return;
        }
    };
    // The main window stays usable beside the account window: a server removed there while
    // being edited here isn't brought back by Salvar.
    if let Some(id) = &form.editing
        && !s.servers.list.iter().any(|sv| &sv.id == id)
    {
        form.error = Some(t!("servers.this_server_was_removed_while").into());
        s.notify_account();
        return;
    }
    let store = s.servers.store_of(&server);
    // An address pasted over the old one may be of a kind kept in another list.
    let left = s.servers.list.iter().find(|sv| sv.id == server.id).map(|old| s.servers.store_of(old)).filter(|old| old.file != store.file);
    let saved = store.save(server.clone(), secret.as_deref()).and_then(|()| left.map_or(Ok(()), |old| old.take_out(&server.id)));
    if let Err(e) = saved {
        form.error = Some(e);
        s.notify_account();
        return;
    }
    openexplorer_gdrive::log(&format!("servidor salvo: {} ({})", server.name, server.address()));
    let edited = form.editing.is_some();
    s.close_account_form();
    s.servers.pool.forget(&server.id);
    let before = s.servers.list.iter().find(|sv| sv.id == server.id).cloned();
    match s.servers.list.iter_mut().find(|sv| sv.id == server.id) {
        Some(old) => *old = server.clone(),
        None => s.servers.list.push(server.clone()),
    }
    let moved = before.as_ref().is_some_and(|old| old.root != server.root);
    if let Some(old) = before.filter(|_| moved) {
        crate::encrypted::rerooted(s, &old, &server);
    }
    renew(s, &server, moved);
    rebase(s, &server.id);
    let key = match &server.host_key {
        Some(k) if !edited => tr!("servers.server_key_key", key = k),
        _ => String::new(),
    };
    s.status = if edited {
        tr!("servers.server_changed_name_address_key", name = server.name, address = server.address(), key)
    } else {
        tr!("servers.server_added_name_address_key", name = server.name, address = server.address(), key)
    };
    if !edited {
        let p = s.active;
        crate::navigate(s, p, folder(&server, Vec::new()));
    }
    s.notify_main();
}

/// Panes (and what Copiar picked up) on `server` as it was go on with it as it is now; with
/// another folder to start in (`moved`), the folders under the old one mean nothing there.
fn renew(s: &mut State, server: &Server, moved: bool) {
    let renew = |l: &mut Location| {
        if let Location::Server { server: sv, path, find } = l
            && sv.id == server.id
        {
            **sv = server.clone();
            if moved {
                path.clear();
                *find = None;
            }
        }
    };
    for p in 0..crate::layout::MAX_PANES {
        let pane = &mut s.panes[p];
        pane.back.iter_mut().chain(pane.forward.iter_mut()).for_each(renew);
    }
    if let Some(clip) = &mut s.clip {
        renew(&mut clip.from);
    }
    for (from, _) in &mut s.clip_extra {
        renew(from);
    }
    s.tree.server_changed(&server.id);
    // The panes on it show it again, read with its new settings.
    for p in 0..crate::layout::MAX_PANES {
        let mut here = s.panes[p].loc.clone();
        let before = here.clone();
        renew(&mut here);
        if here != before {
            crate::switch(s, p, here);
        }
    }
}

/// The encrypted folders kept on server `id` take it as it now is, or none once it's gone: in
/// the list and wherever they're shown. Their connections, made through the old one, go.
pub(crate) fn rebase(s: &mut State, id: &str) {
    let base = s.servers.list.iter().find(|sv| sv.id == id).cloned().map(Box::new);
    let mut on = Vec::new();
    for f in s.servers.list.iter_mut().filter(|f| f.protocol == Protocol::Crypt && f.base_id == id) {
        f.base = base.clone();
        on.push(f.clone());
    }
    for f in on {
        s.servers.pool.forget(&f.id);
        renew(s, &f, false);
    }
}

/// Forgets a server and its password, or a cloud account and its secrets, and the encrypted
/// folders kept on it with theirs; panes on them go home.
pub fn remove(s: &mut State, id: &str) {
    let server = s.servers.list.iter().find(|sv| sv.id == id).cloned();
    let account = server.as_ref().and_then(|sv| Some((Account::of(sv)?, sv)));
    match account {
        Some((account, sv)) => {
            if !crate::accounts::remove(s, account, sv) {
                return;
            }
        }
        // A server, or an encrypted folder: its entry and its password, never what it holds.
        None => {
            let store = server.as_ref().map_or_else(|| s.servers.store.clone(), |sv| s.servers.store_of(sv));
            if let Err(e) = store.remove(id) {
                crate::fail(s, e);
                return;
            }
        }
    }
    // The encrypted folders kept on it go with it, the same way.
    let folders: Vec<String> = s.servers.list.iter().filter(|f| f.protocol == Protocol::Crypt && f.base_id == id).map(|f| f.id.clone()).collect();
    for f in folders {
        remove(s, &f);
    }
    s.servers.pool.forget(id);
    let name = server.as_ref().map(|sv| sv.name.as_str()).unwrap_or_default();
    s.servers.list.retain(|sv| sv.id != id);
    s.tree.server_changed(id);
    let on = |l: &Location| matches!(l, Location::Server { server, .. } if server.id == id);
    if s.clip.as_ref().is_some_and(|c| on(&c.from)) {
        s.clip = None;
        s.clip_extra.clear();
    } else {
        s.clip_extra.retain(|(from, _)| !on(from));
    }
    let show_hidden = s.settings.show_hidden;
    let enabled = s.settings.expandable_folders;
    for p in 0..crate::layout::MAX_PANES {
        s.panes[p].back.retain(|l| !on(l));
        s.panes[p].forward.retain(|l| !on(l));
        crate::expand::purge_matching_locations(&mut s.panes[p], on, show_hidden, enabled);
        let miller_root_gone = crate::miller::purge_matching_locations_live(s, p, on);
        if !s.tabs[p].is_picker() && (on(&s.panes[p].loc) || miller_root_gone) {
            crate::switch(s, p, Location::home());
        }
    }
    crate::tabs::purge_locations(s, on, &Location::home());
    rebase(s, id);
    s.status = match account {
        Some((account, _)) => crate::accounts::removed(account, name),
        None => tr!("servers.server_removed_name", name),
    };
}
