//! Arabic/English string table for the store UI.
//!
//! Every user-facing string lives here exactly once per language; the
//! macro builds both tables from one definition, so a key cannot exist
//! in one language without the other (and a test asserts no entry is
//! empty). Package names, package summaries, and nawa's own error
//! messages are data, not UI strings, and are never translated (the
//! catalog's summaries are English, so they stay English in Arabic
//! mode until nawa emits localized summaries). Group names and
//! descriptions are the exception: nawa emits `name_en`/`name_ar`
//! pairs and the UI picks by language (see `nawa::Group`).
//!
//! Arabic is the default and is right-to-left; English is left-to-right.
//! The active language is process-global because rendering helpers are
//! free functions without access to the app state; only the UI thread
//! sets it (on startup and on toggle), and workers never render.

use std::sync::atomic::{AtomicU8, Ordering};

/// Interface language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    #[default]
    Arabic,
    English,
}

impl Lang {
    pub fn other(self) -> Lang {
        match self {
            Lang::Arabic => Lang::English,
            Lang::English => Lang::Arabic,
        }
    }

    pub fn is_rtl(self) -> bool {
        self == Lang::Arabic
    }

    /// Persisted form (`ar` / `en`).
    pub fn code(self) -> &'static str {
        match self {
            Lang::Arabic => "ar",
            Lang::English => "en",
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        match code.trim() {
            "ar" => Some(Lang::Arabic),
            "en" => Some(Lang::English),
            _ => None,
        }
    }

    pub fn strings(self) -> &'static Strings {
        match self {
            Lang::Arabic => &ARABIC,
            Lang::English => &ENGLISH,
        }
    }

    /// Byte-size units, smallest first.
    pub fn units(self) -> [&'static str; 5] {
        match self {
            Lang::Arabic => ["بايت", "ك.ب", "م.ب", "ج.ب", "ت.ب"],
            Lang::English => ["B", "KB", "MB", "GB", "TB"],
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// The language the UI is currently rendering in (Arabic until set).
pub fn current() -> Lang {
    if CURRENT.load(Ordering::Relaxed) == 1 {
        Lang::English
    } else {
        Lang::Arabic
    }
}

pub fn set_current(lang: Lang) {
    CURRENT.store(u8::from(lang == Lang::English), Ordering::Relaxed);
}

/// The active language's string table.
pub fn strings() -> &'static Strings {
    current().strings()
}

macro_rules! define_strings {
    ($($name:ident: $arabic:expr, $english:expr);* $(;)?) => {
        /// One language's UI strings. Templates carry `{placeholder}`
        /// markers the caller substitutes.
        pub struct Strings {
            $(pub $name: &'static str,)*
        }

        impl Strings {
            /// Every `(key, value)` pair, for completeness tests.
            #[cfg(test)]
            pub fn entries(&self) -> Vec<(&'static str, &'static str)> {
                vec![$((stringify!($name), self.$name),)*]
            }
        }

        static ARABIC: Strings = Strings {
            $($name: $arabic,)*
        };

        static ENGLISH: Strings = Strings {
            $($name: $english,)*
        };
    };
}

define_strings! {
    store_name: "متجر فاسيلا", "Faseela Store";
    home: "الرئيسية", "Home";
    categories: "التصنيفات", "Categories";
    library: "المكتبة", "Library";
    updates: "التحديثات", "Updates";
    appearance: "المظهر", "Appearance";
    // The toggle is labeled with the language it switches to.
    other_language: "English", "العربية";
    search_hint: "ابحث عن التطبيقات والحزم…", "Search apps and packages…";
    searching: "جارٍ البحث…", "Searching…";
    all_packages: "كل الحزم", "All packages";
    search_results_for: "نتائج البحث عن «{term}»", "Search results for “{term}”";
    search_failed: "فشل البحث", "Search failed";
    no_results: "لا نتائج", "No results";
    no_results_desc: "لا توجد حزم مطابقة. جرّب كلمة بحث أخرى.",
        "No matching packages. Try another search term.";
    showing_first_results: "يُعرض أول {shown} نتيجة من {total}. ضيّق كلمة البحث.",
        "Showing the first {shown} of {total} results. Narrow your search.";
    loading_groups: "جارٍ تحميل المجموعات…", "Loading groups…";
    groups_failed: "تعذّر تحميل المجموعات", "Couldn't load groups";
    no_groups: "لا توجد مجموعات", "No groups";
    no_groups_desc: "لم يُرجع nawa أي مجموعات حزم.", "nawa returned no package groups.";
    all: "الكل", "All";
    empty_group: "مجموعة فارغة", "Empty group";
    empty_group_desc: "لا تحتوي هذه المجموعة على حزم.", "This group contains no packages.";
    showing_first_group: "يُعرض أول {shown} حزمة من {total}. استخدم البحث للوصول إلى الباقي.",
        "Showing the first {shown} of {total} packages. Use search to reach the rest.";
    group_unavailable: "المجموعة غير متاحة", "Group unavailable";
    group_unavailable_desc: "اختر مجموعة أخرى من الأعلى.", "Choose another group above.";
    back: "رجوع", "Back";
    loading_package: "جارٍ تحميل معلومات الحزمة…", "Loading package information…";
    package_failed: "تعذّر تحميل معلومات الحزمة", "Couldn't load package information";
    installed_badge: "مثبتة", "Installed";
    installed_state: "مثبت", "Installed";
    free: "مجاني", "Free";
    update_available_badge: "يوجد تحديث", "Update available";
    install: "تثبيت", "Install";
    remove: "إزالة", "Remove";
    upgrade: "تحديث", "Update";
    open: "فتح", "Open";
    preparing_plan: "جارٍ إعداد خطة {action}…", "Preparing the {action} plan…";
    screenshots: "لقطات الشاشة", "Screenshots";
    screenshots_note: "لقطات الشاشة الحقيقية قادمة مع كتالوج المتجر.",
        "Real screenshots are coming with the store catalog.";
    description: "الوصف", "Description";
    additional_info: "معلومات إضافية", "Additional information";
    version: "الإصدار", "Version";
    installed_version: "الإصدار المثبت", "Installed version";
    available_update: "التحديث المتاح", "Available update";
    architecture: "المعمارية", "Architecture";
    category: "التصنيف", "Category";
    license: "الترخيص", "License";
    installed_size: "الحجم بعد التثبيت", "Size after installation";
    install_reason: "سبب التثبيت", "Install reason";
    depends_on: "يعتمد على", "Depends on";
    build_dependencies: "اعتماديات البناء", "Build dependencies";
    installed_filter_hint: "ابحث في الحزم المثبتة…", "Search installed packages…";
    refresh_list: "تحديث القائمة", "Refresh list";
    loading: "جارٍ التحميل…", "Loading…";
    loading_installed: "جارٍ تحميل الحزم المثبتة…", "Loading installed packages…";
    installed_failed: "تعذّر تحميل الحزم المثبتة", "Couldn't load installed packages";
    installed_count: "{count} حزمة مثبتة", "{count} installed packages";
    installed_count_one: "{count} حزمة مثبتة", "{count} installed package";
    matching_suffix: "، {count} مطابقة للبحث", ", {count} matching the search";
    no_installed: "لا توجد حزم مثبتة", "No installed packages";
    no_installed_desc: "لم يُرجع nawa أي حزم مثبتة على هذا الجهاز.",
        "nawa returned no installed packages on this device.";
    no_matching: "لا نتائج مطابقة", "No matching results";
    no_matching_desc: "لا توجد حزمة مثبتة بهذا الاسم. جرّب كلمة أخرى.",
        "No installed package has this name. Try another term.";
    showing_first_installed: "يُعرض أول {shown} حزمة من {total}. ضيّق البحث.",
        "Showing the first {shown} of {total} packages. Narrow your search.";
    update_selected: "تحديث المحدد ({count})", "Update selected ({count})";
    update_all: "تحديث الكل", "Update all";
    recheck: "إعادة الفحص", "Check again";
    checking: "جارٍ الفحص…", "Checking…";
    checking_updates: "جارٍ فحص التحديثات…", "Checking for updates…";
    updates_failed: "تعذّر فحص التحديثات", "Couldn't check for updates";
    all_updated: "كل شيء محدّث", "Everything is up to date";
    all_updated_desc: "لا توجد تحديثات متاحة حاليًا.", "No updates are available right now.";
    updates_available: "{count} تحديث متاح", "{count} updates available";
    updates_available_one: "{count} تحديث متاح", "{count} update available";
    select_all: "تحديد الكل", "Select all";
    clear_selection: "إلغاء التحديد", "Clear selection";
    from_to: "من {from} إلى {to}", "from {from} to {to}";
    showing_first_updates: "يُعرض أول {shown} تحديث من {total}. «تحديث الكل» يشمل الجميع.",
        "Showing the first {shown} of {total} updates. “Update all” includes everything.";
    cancel: "إلغاء", "Cancel";
    close: "إغلاق", "Close";
    ok: "حسنًا", "OK";
    confirm_install: "تأكيد التثبيت", "Confirm installation";
    confirm_remove: "تأكيد الإزالة", "Confirm removal";
    confirm_upgrade: "تأكيد التحديث", "Confirm update";
    installing: "جارٍ التثبيت", "Installing";
    removing: "جارٍ الإزالة", "Removing";
    upgrading: "جارٍ التحديث", "Updating";
    install_success: "تم التثبيت بنجاح", "Installed successfully";
    remove_success: "تمت الإزالة بنجاح", "Removed successfully";
    upgrade_success: "تم التحديث بنجاح", "Updated successfully";
    install_failure: "فشل التثبيت", "Installation failed";
    remove_failure: "فشلت الإزالة", "Removal failed";
    upgrade_failure: "فشل التحديث", "Update failed";
    plan_intro: "سيقوم nawa بتنفيذ {verb} على {count} حزمة:",
        "nawa will {verb} {count} packages:";
    plan_intro_one: "سيقوم nawa بتنفيذ {verb} على {count} حزمة:",
        "nawa will {verb} {count} package:";
    download_size: "تنزيل {size}", "Download {size}";
    size_label: "حجم {size}", "Size {size}";
    download_total: "إجمالي التنزيل", "Total download";
    installed_total: "الحجم الإجمالي بعد التنفيذ", "Total size after installation";
    plan_blocked: "هذه الخطة محظورة ولا يمكن تنفيذها",
        "This plan is blocked and cannot be carried out";
    running: "جارٍ التنفيذ…", "Working…";
    working: "جارٍ العمل…", "Working…";
    error_title: "حدث خطأ", "Something went wrong";
    plan_failed_wrapper: "تعذّر إعداد خطة التنفيذ. لم يتغيّر شيء على الجهاز.",
        "Couldn't prepare the execution plan. Nothing on this device was changed.";
    details: "التفاصيل", "Details";
    retry: "إعادة المحاولة", "Try again";
    featured_group: "مجموعة مميزة", "Featured group";
    group_package_count: "{count} حزمة في هذه المجموعة", "{count} packages in this group";
    group_package_count_one: "{count} حزمة في هذه المجموعة", "{count} package in this group";
    view_group: "عرض المجموعة", "View group";
    view_all: "عرض الكل", "See all";
    view_packages: "عرض الحزم", "View packages";
    package_count: "{count} حزمة", "{count} packages";
    package_count_one: "{count} حزمة", "{count} package";
    package_kind: "حزمة {kind}", "{kind} package";
    kind_mandatory: "أساسية", "Mandatory";
    kind_default: "افتراضية", "Default";
    kind_optional: "اختيارية", "Optional";
    reason_explicit: "مثبتة صراحةً", "Explicitly installed";
    reason_dependency: "اعتمادية", "Dependency";
    reason_group: "ضمن مجموعة", "Part of a group";
    install_noun: "تثبيت", "installation";
    remove_noun: "إزالة", "removal";
    upgrade_noun: "تحديث", "update";
    install_plan_verb: "تثبيت", "install";
    remove_plan_verb: "إزالة", "remove";
    upgrade_plan_verb: "تحديث", "update";
    list_separator: "، ", ", ";
    // Package category labels. nawa reports the category as the recipe
    // tree's directory slug (English, e.g. "browser"); these are the
    // store's presentation labels for the known slugs. An unknown slug
    // passes through verbatim (data-owned).
    flathub: "Flathub", "Flathub";
    flathub_source: "المصدر: Flathub", "Source: Flathub";
    faseela_source: "المصدر: مستودع فاسيلا", "Source: Faseela repository";
    flathub_desc: "تطبيقات عالمية من Flathub، تُثبّت عبر Flatpak.",
        "Global applications from Flathub, installed via Flatpak.";
    loading_flathub: "جارٍ تحميل كتالوج Flathub…", "Loading the Flathub catalog…";
    flathub_failed: "تعذّر تحميل Flathub", "Couldn't load Flathub";
    flathub_offline_desc: "تحقق من الاتصال بالإنترنت ثم أعد المحاولة.",
        "Check your internet connection and try again.";
    no_flathub_results: "لا تطبيقات مطابقة في Flathub", "No matching Flathub apps";
    flathub_count: "{count} تطبيق في Flathub", "{count} Flathub apps";
    flathub_count_one: "{count} تطبيق في Flathub", "{count} Flathub app";
    showing_first_flathub: "يُعرض أول {shown} تطبيق من {total}. استخدم البحث للوصول إلى الباقي.",
        "Showing the first {shown} of {total} apps. Use search to reach the rest.";
    flathub_installed: "تطبيقات Flathub المثبتة", "Installed Flathub apps";
    flathub_updates: "تحديثات Flathub", "Flathub updates";
    update_flathub_all: "تحديث تطبيقات Flathub", "Update Flathub apps";
    confirm_flathub_intro: "سيقوم Flatpak بتنفيذ {verb} على {count} تطبيق من Flathub:",
        "Flatpak will {verb} {count} Flathub apps:";
    confirm_flathub_intro_one: "سيقوم Flatpak بتنفيذ {verb} على {count} تطبيق من Flathub:",
        "Flatpak will {verb} {count} Flathub app:";
    download_size_label: "حجم التنزيل", "Download size";
    runtime: "بيئة التشغيل", "Runtime";
    app_id: "معرّف التطبيق", "Application ID";
    cat_base: "الأساسيات", "Base";
    cat_boot: "الإقلاع", "Boot";
    cat_browser: "المتصفحات", "Browsers";
    cat_cinnamon: "Cinnamon", "Cinnamon";
    cat_containers: "الحاويات", "Containers";
    cat_creative: "الإبداع", "Creative";
    cat_desktop: "سطح المكتب", "Desktop";
    cat_development: "التطوير", "Development";
    cat_devtools: "أدوات التطوير", "Development tools";
    cat_flatpak: "Flatpak", "Flatpak";
    cat_games: "الألعاب", "Games";
    cat_graphics: "الرسوميات", "Graphics";
    cat_greeter: "شاشة الدخول", "Greeter";
    cat_internet: "الإنترنت", "Internet";
    cat_libs: "المكتبات", "Libraries";
    cat_mate: "MATE", "MATE";
    cat_media: "الوسائط", "Media";
    cat_messaging: "المراسلة", "Messaging";
    cat_multimedia: "الوسائط المتعددة", "Multimedia";
    cat_net: "الشبكة", "Network";
    cat_networking: "الشبكات", "Networking";
    cat_office: "المكتب", "Office";
    cat_peripherals: "الطرفيات", "Peripherals";
    cat_security: "الأمان", "Security";
    cat_system: "النظام", "System";
    cat_toolchain: "سلسلة الأدوات", "Toolchain";
    cat_tools: "الأدوات", "Tools";
    cat_xfce: "Xfce", "Xfce";
    cat_xorg: "Xorg", "Xorg";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_string_exists_in_both_languages() {
        let arabic = Lang::Arabic.strings().entries();
        let english = Lang::English.strings().entries();
        assert_eq!(arabic.len(), english.len());
        assert!(arabic.len() > 80, "string table shrank: {}", arabic.len());
        for ((ar_key, ar_value), (en_key, en_value)) in arabic.iter().zip(english.iter()) {
            assert_eq!(ar_key, en_key);
            assert!(!ar_value.trim().is_empty(), "empty Arabic string: {ar_key}");
            assert!(
                !en_value.trim().is_empty(),
                "empty English string: {en_key}"
            );
        }
        for lang in [Lang::Arabic, Lang::English] {
            assert!(lang.units().iter().all(|unit| !unit.is_empty()));
        }
    }

    #[test]
    fn templates_carry_the_same_placeholders_in_both_languages() {
        fn placeholders(template: &str) -> Vec<&str> {
            let mut found = Vec::new();
            let mut rest = template;
            while let Some(start) = rest.find('{') {
                let Some(end) = rest[start..].find('}') else {
                    break;
                };
                found.push(&rest[start..=start + end]);
                rest = &rest[start + end + 1..];
            }
            found.sort_unstable();
            found
        }

        let arabic = Lang::Arabic.strings().entries();
        let english = Lang::English.strings().entries();
        for ((key, ar_value), (_, en_value)) in arabic.iter().zip(english.iter()) {
            assert_eq!(
                placeholders(ar_value),
                placeholders(en_value),
                "placeholder mismatch: {key}"
            );
        }
    }

    #[test]
    fn language_code_round_trips_and_defaults_to_arabic() {
        assert_eq!(Lang::default(), Lang::Arabic);
        assert!(Lang::Arabic.is_rtl());
        assert!(!Lang::English.is_rtl());
        for lang in [Lang::Arabic, Lang::English] {
            assert_eq!(Lang::from_code(lang.code()), Some(lang));
            assert_eq!(lang.other().other(), lang);
        }
        assert_eq!(Lang::from_code("fr"), None);
        assert_eq!(Lang::from_code(""), None);
    }
}
