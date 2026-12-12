//! Labs › GNOME focus strings: the Labs card title and summary.
//!
//! Not yet reviewed by native speakers, like their neighbouring tables.

/// Columns: Polish, Chinese (Simplified), Japanese, German, Spanish, Ukrainian.
#[rustfmt::skip]
pub(super) const TRANSLATIONS: &[(&str, [&str; 6])] = &[
    ("GNOME focus", ["Fokus GNOME", "GNOME 焦点", "GNOME フォーカス", "GNOME-Fokus", "Foco de GNOME", "Фокус GNOME"]),
    ("Use the separately installed Hex Focus Bridge GNOME extension, then log out and back in, so Modes can switch by app on GNOME Wayland", ["Użyj osobno zainstalowanego rozszerzenia GNOME Hex Focus Bridge, a następnie wyloguj się i zaloguj ponownie, aby Tryby mogły przełączać się według aplikacji w GNOME Wayland", "使用单独安装的 Hex Focus Bridge GNOME 扩展，然后注销并重新登录，让模式可以在 GNOME Wayland 上按应用切换", "別途インストールした Hex Focus Bridge GNOME 拡張機能を使い、ログアウトしてから再度ログインすると、GNOME Wayland でモードがアプリごとに切り替わります", "Nutze die separat installierte GNOME-Erweiterung Hex Focus Bridge und melde dich danach ab und wieder an, damit Modi auf GNOME Wayland nach Anwendung wechseln können", "Usa la extensión de GNOME Hex Focus Bridge instalada por separado y luego cierra sesión y vuelve a entrar, para que los modos cambien según la aplicación en GNOME Wayland", "Використовуйте окремо встановлене розширення GNOME Hex Focus Bridge, а потім вийдіть із сеансу й увійдіть знову, щоб режими могли перемикатися за програмою в GNOME Wayland"]),
];

pub(super) const FRENCH: &[(&str, &str)] = &[
    ("GNOME focus", "Focus GNOME"),
    (
        "Use the separately installed Hex Focus Bridge GNOME extension, then log out and back in, so Modes can switch by app on GNOME Wayland",
        "Utilisez l'extension GNOME Hex Focus Bridge installée séparément, puis déconnectez-vous et reconnectez-vous, afin que les modes changent selon l'application sous GNOME Wayland",
    ),
];

pub(super) const PORTUGUESE: &[(&str, &str)] = &[
    ("GNOME focus", "Foco do GNOME"),
    (
        "Use the separately installed Hex Focus Bridge GNOME extension, then log out and back in, so Modes can switch by app on GNOME Wayland",
        "Use a extensão do GNOME Hex Focus Bridge instalada separadamente e depois saia e entre novamente, para que os modos mudem por aplicativo no GNOME Wayland",
    ),
];

pub(super) const RUSSIAN: &[(&str, &str)] = &[
    ("GNOME focus", "Фокус GNOME"),
    (
        "Use the separately installed Hex Focus Bridge GNOME extension, then log out and back in, so Modes can switch by app on GNOME Wayland",
        "Используйте отдельно установленное расширение GNOME Hex Focus Bridge, затем выйдите из сеанса и войдите снова, чтобы режимы переключались по приложению в GNOME Wayland",
    ),
];

pub(super) const HUNGARIAN: &[(&str, &str)] = &[
    ("GNOME focus", "GNOME-fókusz"),
    (
        "Use the separately installed Hex Focus Bridge GNOME extension, then log out and back in, so Modes can switch by app on GNOME Wayland",
        "A külön telepített Hex Focus Bridge GNOME-kiterjesztéssel, majd a kijelentkezéssel és újabb bejelentkezéssel a módok alkalmazásonként válthatnak GNOME Waylanden",
    ),
];

pub(super) const TURKISH: &[(&str, &str)] = &[
    ("GNOME focus", "GNOME odağı"),
    (
        "Use the separately installed Hex Focus Bridge GNOME extension, then log out and back in, so Modes can switch by app on GNOME Wayland",
        "Ayrı olarak kurulan Hex Focus Bridge GNOME uzantısını kullanın, ardından oturumu kapatıp yeniden açın; böylece modlar GNOME Wayland'de uygulamaya göre değişebilir",
    ),
];
