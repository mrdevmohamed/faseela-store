# متجر فسيلة — Faseela Store

متجر برامج رسومي واحد لكل نكهات فسيلة (GNOME وKDE وXFCE وMATE وCinnamon
وSway وCosmic وغيرها)، مبني على مكتبة **faseela-ui** (egui) بواجهة عربية كاملة من اليمين لليسار (RTL) افتراضيًا، مع دعم الإنجليزية
من اليسار لليمين (LTR) ومبدّل لغة في الشريط الجانبي. المتجر لا يدير الحزم بنفسه؛ هو واجهة فوق
مدير الحزم **nawa** ويقوده عبر واجهته البرمجية الرسمية (machine API).

## المميزات (الإصدار الأول)

- تصفّح الحزم حسب المجموعات/التصنيفات (الإنترنت، الوسائط، المكتب،
  التطوير، الألعاب، النظام…)
- بحث فوري بالاسم أو الوصف
- صفحة تفاصيل لكل حزمة: الوصف، الإصدار، الترخيص، الحجم، الاعتماديات،
  وحالة التثبيت
- تثبيت وإزالة الحزم مع حوار تأكيد يعرض خطة العملية وأحجام التنزيل
  والتثبيت قبل التنفيذ
- صفحة التحديثات: الحزم المثبتة التي لها إصدار أحدث في المستودع،
  وتحديثها منفردة أو دفعة واحدة
- صفحة الحزم المثبتة
- واجهة عربية RTL افتراضيًا وإنجليزية LTR (الاختيار محفوظ)، وسمات
  فاتحة وداكنة من faseela-ui
- تصميم على طراز Microsoft Store: شريط تنقّل جانبي (الرئيسية،
  التصنيفات، المكتبة، التحديثات)، بحث بارز في الأعلى، بانر مميز،
  وصفوف أفقية لبطاقات البرامج في الرئيسية

## البناء والتشغيل

المتطلبات: Rust حديث (1.95 أو أحدث)، و`nawa` مثبّت على النظام، و
polkit (`pkexec`) لتنفيذ عمليات التثبيت/الإزالة/التحديث بصلاحيات
المسؤول. على لينكس تحتاج أيضًا مكتبات تطوير الواجهة الرسومية
(X11/Wayland/OpenGL) عند البناء من المصدر — انظر خطوة التثبيت في
`.github/workflows/ci.yml` لقائمة الحزم على Ubuntu/Debian.

```sh
cargo run --release
```

### متغيرات البيئة

| المتغير | المعنى |
| --- | --- |
| `FASEELA_STORE_NAWA_BIN` | مسار ملف `nawa` التنفيذي (الافتراضي: `nawa` من `PATH`، أو `/usr/bin/nawa` عند التنفيذ عبر pkexec) |
| `FASEELA_STORE_FLATPAK_BIN` | مسار ملف `flatpak` التنفيذي (الافتراضي: `flatpak` من `PATH`، أو `/usr/bin/flatpak` عند التنفيذ عبر pkexec) |
| `FASEELA_STORE_FLATPAK_REMOTE` | اسم مصدر Flatpak (الافتراضي: `flathub`) |
| `FASEELA_STORE_PKEXEC=0` | تعطيل `pkexec`: تنفيذ عمليات التعديل مباشرة بدون طلب صلاحيات. للتطوير والاختبار فقط (مثلًا مع `tools/fake-nawa` و`tools/fake-flatpak`) — لا تستخدمه على نظام حقيقي |

مثال للتشغيل التجريبي بدون nawa حقيقي وبدون صلاحيات، باستخدام المحاكي
المرفق (بيانات وهمية واقعية، مناسب للقطات الشاشة):

```sh
FASEELA_STORE_NAWA_BIN=$PWD/tools/fake-nawa FASEELA_STORE_PKEXEC=0 \
  FASEELA_STORE_FLATPAK_BIN=$PWD/tools/fake-flatpak \
  cargo run --release
```

### خيارات سطر الأوامر (للقطات الشاشة والاختبار)

تفتح هذه الخيارات المتجر على حالة محددة مباشرة، لتسهيل لقطات الشاشة
والاختبارات البصرية (`--help` يعرض القيم المقبولة بالضبط):

| الخيار | المعنى |
| --- | --- |
| `--page <name>` | فتح صفحة معينة عند بدء التشغيل (مثل صفحة التحديثات أو المثبتة) |
| `--theme <name>` | اختيار السمة عند بدء التشغيل (فاتحة/داكنة) |
| `--package <name>` | فتح صفحة تفاصيل حزمة معينة مباشرة |
| `--search <term>` | بدء التشغيل بنص بحث جاهز في خانة البحث |

```sh
cargo run --release -- --theme dark --package firefox
cargo run --release -- --page updates
cargo run --release -- --search vlc
```

## المعمارية

المتجر عميل رفيع فوق **nawa machine API** (`--json`، schema 1):

- كل استدعاء `--json` يطبع مستند JSON واحدًا على stdout يحمل
  `"schema": 1` و`"command"`؛ التقدم والرسائل تذهب إلى stderr،
  والأخطاء مستند JSON على stderr مع كود خروج غير صفري.
- القراءات (`search`، `info`، `query`، `outdated --from repo`،
  `group list --available`) تعمل بدون صلاحيات.
- عمليات التعديل تتبع تدفقًا ثابتًا: أولًا `--dry-run --json` للحصول
  على **الخطة** (الحزم، الأحجام، المصدر)، ثم تأكيد المستخدم في
  الواجهة، ثم إعادة التنفيذ مع `--yes` (و`--from-repo` للتثبيت حتى
  لا يبدأ المتجر بناءً من المصدر أبدًا بصمت) عبر `pkexec`، فيظهر طلب
  كلمة مرور المسؤول من polkit باسم العملية
  (`org.faseela.nawa.install` / `.remove` / `.upgrade`).
- أثناء التنفيذ تُقرأ أسطر التقدم `[n/total] …` من stderr لعرض شريط
  التقدم؛ لا توجد أحداث تقدم منظمة (JSON Lines) في schema 1 بعد.
- خطة تحتوي حزمًا مصدرها `"build"` (بناء من المصدر) لا تُنفَّذ من
  المتجر؛ المتجر يثبّت من المستودع الثنائي فقط.

## خارطة الطريق / خارج نطاق الإصدار الأول

- Flathub / Flatpak كمصدر إضافي للتطبيقات
- بيانات كتالوج غنية: لقطات شاشة وأيقونات وأوصاف طويلة للتطبيقات
  (schema الحالية لا تحملها بعد)
- إشعارات سطح مكتب عند توفر تحديثات، وفحص تحديثات في الخلفية
- تقييمات ومراجعات، وقوائم مميزة/محررية

---

# Faseela Store

One graphical software store shared by every Faseela flavor (GNOME, KDE,
XFCE, MATE, Cinnamon, Sway, Cosmic, …), built on **faseela-ui** (egui)
with a full Arabic right-to-left (RTL) interface by default and an
English left-to-right (LTR) mode, switchable from the navigation rail. The store does not
manage packages itself; it is a front-end over the **nawa** package
manager, driven through nawa's official machine API.

## Features (v1)

- Browse packages by group/category (Internet, Multimedia, Office,
  Development, Games, System, …)
- Instant search by name or summary
- A details page per package: summary, version, license, size,
  dependencies, and install state
- Install and remove with a confirmation dialog showing the operation
  plan and download/install sizes before anything runs
- Updates page: installed packages with a newer version in the
  repository, upgradable individually or all at once
- Installed-packages page
- Arabic RTL UI by default, English LTR one toggle away (the choice
  is persisted), light and dark faseela-ui themes. Group names and
  descriptions follow the UI language (nawa's `name_en`/`name_ar`
  pairs, canonical text as fallback); package summaries are catalog
  data and currently English in both modes

## Build & run

Requirements: a recent Rust toolchain (1.95+), `nawa` installed on the
system, and polkit (`pkexec`) so install/remove/upgrade run with admin
privileges. Building from source on Linux also needs the GUI development
libraries (X11/Wayland/OpenGL) — see the install step in
`.github/workflows/ci.yml` for the Ubuntu/Debian package list.

```sh
cargo run --release
```

### Environment variables

| Variable | Meaning |
| --- | --- |
| `FASEELA_STORE_NAWA_BIN` | Path to the `nawa` executable (default: `nawa` from `PATH`, or `/usr/bin/nawa` when run through pkexec) |
| `FASEELA_STORE_FLATPAK_BIN` | Path to the `flatpak` binary (default: `flatpak` from `PATH`, or `/usr/bin/flatpak` when run through pkexec) |
| `FASEELA_STORE_FLATPAK_REMOTE` | Flatpak remote name (default: `flathub`) |
| `FASEELA_STORE_PKEXEC=0` | Disable `pkexec`: run mutations directly without an admin prompt. Development/testing only (e.g. with `tools/fake-nawa` and `tools/fake-flatpak`) — never on a real system |

Try it without a real nawa and without privileges, using the bundled
shim (realistic fake data, meant for screenshots):

```sh
FASEELA_STORE_NAWA_BIN=$PWD/tools/fake-nawa FASEELA_STORE_PKEXEC=0 \
  FASEELA_STORE_FLATPAK_BIN=$PWD/tools/fake-flatpak \
  cargo run --release
```

### Command-line flags (screenshots & testing)

These open the store in a specific state, for screenshots and visual
tests (`--help` lists the exact accepted values):

| Flag | Meaning |
| --- | --- |
| `--page <name>` | Open a specific page at startup (e.g. updates or installed) |
| `--theme <name>` | Pick the theme at startup (light/dark) |
| `--package <name>` | Open a package's details page directly |
| `--search <term>` | Start with a search term already entered |

```sh
cargo run --release -- --theme dark --package firefox
cargo run --release -- --page updates
cargo run --release -- --search vlc
```

## Architecture

The store is a thin client over the **nawa machine API** (`--json`,
schema 1):

- Every `--json` invocation prints exactly one JSON document on stdout
  carrying `"schema": 1` and `"command"`; progress and messages go to
  stderr, and failures are a JSON error document on stderr with a
  non-zero exit code.
- Reads (`search`, `info`, `query`, `outdated --from repo`,
  `group list --available`) need no privileges.
- Mutations follow a fixed flow: first `--dry-run --json` to get the
  **plan** (packages, sizes, source), then user confirmation in the
  GUI, then re-run with `--yes` (plus `--from-repo` for installs, so
  the store never silently starts a source build) through `pkexec`, so
  polkit shows the admin prompt named after the operation
  (`org.faseela.nawa.install` / `.remove` / `.upgrade`).
- During execution, `[n/total] …` progress lines are read from stderr
  to drive the progress bar; structured progress events (JSON Lines)
  do not exist in schema 1 yet.
- A plan containing `"build"`-source packages (source builds) is never
  applied from the store; the store installs from the binary
  repository only.

## Roadmap / out of scope for v1

- Flathub / Flatpak as an additional app source
- Rich catalog metadata: app screenshots, icons, long descriptions
  (the current schema does not carry them yet)
- Desktop notifications for available updates, background update checks
- Ratings, reviews, and featured/editorial lists
