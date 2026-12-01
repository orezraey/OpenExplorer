//! Cloud services reached through WebDAV, offered ready-made in "Registrar conta": each one's
//! server and folder filled in, and what to type where, so a user needs only their login. The
//! addresses are the ones each provider documents for WebDAV (checked on 2026-11-26).
//!
//! Some put the account in the address: Stack (the TransIP account), kDrive (the drive's id) and
//! Onlime (the hosting, which is also the login) are typed as that part alone and the address is
//! made from it; InfiniCLOUD's address is copied whole from the user's page there.

use openexplorer_i18n::{Key, key, text};
use openexplorer_remote::Brand;

/// Where a service's server is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    /// One server for everyone.
    Fixed(&'static str),
    /// Made from a part the user types (`{}` in the pattern), named by `label`.
    Part { pattern: &'static str, label: Key, hint: Key },
    /// Made from the user name.
    FromUser(&'static str),
    /// Copied whole from the provider's page.
    Pasted { hint: &'static str },
}

pub struct Service {
    pub brand: Brand,
    pub name: &'static str,
    /// One line under the name in the catalog.
    pub about: Key,
    /// Words the catalog's search finds it by, besides its name.
    pub keywords: &'static str,
    pub host: Host,
    /// The WebDAV folder, empty for the server's root.
    pub root: &'static str,
    pub user: Key,
    pub password: Key,
    /// Where the password comes from and what else to know, shown under the fields.
    pub note: Key,
    pub business: bool,
    /// The server takes the user name in lower case only.
    pub lowercase_user: bool,
}

impl Service {
    pub fn about(&self) -> &'static str {
        text(self.about)
    }

    pub fn user_label(&self) -> &'static str {
        text(self.user)
    }

    pub fn password_label(&self) -> &'static str {
        text(self.password)
    }

    pub fn note(&self) -> &'static str {
        text(self.note)
    }

    /// The server's name, from what was typed in the server field and as the user name: the
    /// fixed server, the pattern filled with a bare part, or what was typed when it's already an
    /// address (it has a dot).
    pub fn host_for(&self, typed: &str, user: &str) -> String {
        let typed = typed.trim();
        match self.host {
            Host::Fixed(h) => h.to_string(),
            Host::Part { pattern, .. } if !typed.is_empty() && !typed.contains('.') => pattern.replace("{}", typed),
            Host::FromUser(pattern) if !user.trim().is_empty() => pattern.replace("{}", user.trim()),
            Host::Part { .. } | Host::FromUser(_) | Host::Pasted { .. } => typed.to_string(),
        }
    }
}

const SERVICES: &[Service] = &[
    Service {
        brand: Brand::Koofr,
        name: "Koofr",
        about: key!("services.webdav_e_mail_and_app"),
        keywords: "koofr webdav nuvem cloud europa europe",
        host: Host::Fixed("app.koofr.net"),
        root: "/dav/Koofr",
        user: key!("services.account_e_mail"),
        password: key!("services.app_password"),
        note: key!("services.create_an_app_password_on"),
        business: false,
        lowercase_user: false,
    },
    Service {
        brand: Brand::InfiniCloud,
        name: "InfiniCLOUD",
        about: key!("services.webdav_user_id_and_apps"),
        keywords: "infinicloud infini teracloud webdav nuvem cloud japão japan",
        host: Host::Pasted { hint: "https://xxx.teracloud.jp/dav/" },
        root: "/dav/",
        user: key!("services.user_id"),
        password: key!("services.apps_password"),
        note: key!("services.on_your_infinicloud_my_page"),
        business: false,
        lowercase_user: false,
    },
    Service {
        brand: Brand::MagentaCloud,
        name: "MagentaCLOUD",
        about: key!("services.telekom_webdav_with_a_separate"),
        keywords: "magentacloud magenta telekom deutsche webdav nuvem cloud alemanha germany",
        host: Host::Fixed("magentacloud.de"),
        root: "/remote.php/webdav",
        user: key!("services.e_mail_or_telekom_login"),
        password: key!("services.webdav_password"),
        note: key!("services.create_a_separate_password_in"),
        business: false,
        lowercase_user: false,
    },
    Service {
        brand: Brand::MailRu,
        name: "Mail.ru Cloud",
        about: key!("services.webdav_e_mail_and_app"),
        keywords: "mail.ru mailru облако webdav nuvem cloud rússia russia",
        host: Host::Fixed("webdav.cloud.mail.ru"),
        root: "",
        user: key!("services.e_mail_address"),
        password: key!("services.password_for_an_external_app"),
        note: key!("services.the_usual_password_doesnt_work"),
        business: false,
        lowercase_user: false,
    },
    Service {
        brand: Brand::Yandex,
        name: "Yandex Disk",
        about: key!("services.webdav_yandex_360_plan_and"),
        keywords: "yandex disk yandex.disk яндекс диск webdav nuvem cloud",
        host: Host::Fixed("webdav.yandex.ru"),
        root: "",
        user: key!("services.yandex_login"),
        password: key!("services.app_password_webdav"),
        note: key!("services.needs_a_yandex_360_plan"),
        business: false,
        lowercase_user: false,
    },
    Service {
        brand: Brand::Stack,
        name: "Stack",
        about: key!("services.transip_webdav"),
        keywords: "stack transip stackstorage webdav nuvem cloud holanda netherlands",
        host: Host::Part { pattern: "{}.stack.storage", label: key!("services.transip_account"), hint: key!("services.account_name_the_start_of") },
        root: "/remote.php/webdav",
        user: key!("services.stack_user_name_in_lowercase"),
        password: key!("services.password_or_access_token_with"),
        note: key!("services.the_full_address_is_shown"),
        business: true,
        // TransIP: the user name only works in lowercase.
        lowercase_user: true,
    },
    Service {
        brand: Brand::Onlime,
        name: "Onlime limeDRIVE",
        about: key!("services.switzerland_the_hostings_webdav"),
        keywords: "onlime limedrive webdav nuvem cloud suíça suica switzerland hosting",
        host: Host::FromUser("{}-dav.onlime.ch"),
        root: "",
        user: key!("services.hosting_webnnn"),
        password: key!("services.ftps_password"),
        note: key!("services.turn_on_the_hostings_webdav"),
        business: true,
        lowercase_user: false,
    },
    Service {
        brand: Brand::HiDrive,
        name: "HiDrive (STRATO)",
        about: key!("services.webdav_depending_on_the_plan"),
        keywords: "hidrive strato webdav nuvem cloud alemanha germany",
        host: Host::Fixed("webdav.hidrive.strato.com"),
        root: "",
        user: key!("services.hidrive_user_name"),
        password: key!("common.password"),
        note: key!("services.webdav_access_depends_on_the"),
        business: true,
        lowercase_user: true,
    },
    Service {
        brand: Brand::HiDriveIonos,
        name: "HiDrive (IONOS)",
        about: key!("services.webdav_turn_it_on_in"),
        keywords: "hidrive ionos 1&1 webdav nuvem cloud",
        host: Host::Fixed("webdav.hidrive.ionos.com"),
        root: "",
        user: key!("services.hidrive_user_name"),
        password: key!("common.password"),
        note: key!("services.turn_on_webdav_first_in"),
        business: true,
        lowercase_user: true,
    },
    Service {
        brand: Brand::KDrive,
        name: "kDrive",
        about: key!("services.infomaniak_webdav_on_paid_plans"),
        keywords: "kdrive infomaniak ksuite webdav nuvem cloud suíça suica switzerland",
        host: Host::Part { pattern: "{}.connect.kdrive.infomaniak.com", label: key!("services.kdrive_id"), hint: key!("services.the_number_after_drive_in") },
        root: "",
        user: key!("services.infomaniak_e_mail"),
        password: key!("services.application_password"),
        note: key!("services.not_available_on_the_free"),
        business: true,
        lowercase_user: false,
    },
    Service {
        brand: Brand::PCloud,
        name: "pCloud US",
        about: key!("services.webdav_accounts_in_the_us"),
        keywords: "pcloud webdav nuvem cloud eua usa us",
        host: Host::Fixed("webdav.pcloud.com"),
        root: "",
        user: key!("ui.e_mail"),
        password: key!("common.password"),
        note: key!("services.for_accounts_made_in_the"),
        business: false,
        lowercase_user: false,
    },
    Service {
        brand: Brand::PCloudEu,
        name: "pCloud EU",
        about: key!("services.webdav_accounts_in_the_european"),
        keywords: "pcloud webdav nuvem cloud europa europe eu",
        host: Host::Fixed("ewebdav.pcloud.com"),
        root: "",
        user: key!("ui.e_mail"),
        password: key!("common.password"),
        note: key!("services.for_accounts_made_in_the_european_region"),
        business: false,
        lowercase_user: false,
    },
    Service {
        brand: Brand::MailCom,
        name: "Mail.com Cloud",
        about: key!("services.webdav_application_specific_password"),
        keywords: "mail.com mailcom webdav nuvem cloud",
        host: Host::Fixed("storage-file-us.mail.com"),
        root: "",
        user: key!("services.mail_com_address"),
        password: key!("services.application_specific_password"),
        note: key!("services.use_an_application_specific_password"),
        business: false,
        lowercase_user: false,
    },
];

/// Every service, in catalog order.
pub fn all() -> &'static [Service] {
    SERVICES
}

/// The service of `brand`; none for Nextcloud and ownCloud, which are software anyone runs.
pub fn of(brand: Brand) -> Option<&'static Service> {
    SERVICES.iter().find(|s| s.brand == brand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_cloud_brand_is_a_service_once() {
        for b in Brand::ALL {
            let n = SERVICES.iter().filter(|s| s.brand == b).count();
            assert_eq!(n, usize::from(!matches!(b, Brand::Nextcloud | Brand::OwnCloud)), "{b:?}");
        }
    }

    #[test]
    fn addresses_come_from_the_part_typed() {
        let stack = of(Brand::Stack).unwrap();
        assert_eq!(stack.host_for("minhaconta", "ana"), "minhaconta.stack.storage");
        assert_eq!(stack.host_for("https://minhaconta.stack.storage/remote.php/webdav/", "ana"), "https://minhaconta.stack.storage/remote.php/webdav/");
        assert_eq!(of(Brand::KDrive).unwrap().host_for(" 123456 ", "a@b.ch"), "123456.connect.kdrive.infomaniak.com");
        assert_eq!(of(Brand::Onlime).unwrap().host_for("", "web123"), "web123-dav.onlime.ch");
        assert_eq!(of(Brand::Koofr).unwrap().host_for("anything", "a@b.c"), "app.koofr.net");
        assert_eq!(of(Brand::InfiniCloud).unwrap().host_for("https://ana.teracloud.jp/dav/", "ana"), "https://ana.teracloud.jp/dav/");
    }
}
