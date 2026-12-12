//! Labs › GNOME focus strings: the Labs card title and summary.
//!
//! Not yet reviewed by native speakers, like their neighbouring tables.

/// Columns: Polish, Chinese (Simplified), Japanese, German, Spanish, Ukrainian.
#[rustfmt::skip]
pub(super) const TRANSLATIONS: &[(&str, [&str; 6])] = &[
    ("GNOME focus", ["Fokus GNOME", "GNOME 焦点", "GNOME フォーカス", "GNOME-Fokus", "Foco de GNOME", "Фокус GNOME"]),
    ("Use the Hex Focus Bridge GNOME extension to tell which application is in front, so Modes can switch by app on GNOME Wayland", ["Użyj rozszerzenia GNOME Hex Focus Bridge, aby ustalić, która aplikacja jest na wierzchu, dzięki czemu Tryby mogą przełączać się według aplikacji w GNOME Wayland", "使用 Hex Focus Bridge GNOME 扩展识别当前位于最前面的应用，让模式可以在 GNOME Wayland 上按应用切换", "Hex Focus Bridge GNOME 拡張機能を使って最前面のアプリケーションを判定し、GNOME Wayland でモードがアプリごとに切り替わるようにします", "Nutzt die GNOME-Erweiterung Hex Focus Bridge, um zu erkennen, welche Anwendung im Vordergrund ist, damit Modi auf GNOME Wayland nach Anwendung wechseln können", "Usa la extensión de GNOME Hex Focus Bridge para saber qué aplicación está en primer plano, de modo que los modos cambien según la aplicación en GNOME Wayland", "Використовує розширення GNOME Hex Focus Bridge, щоб визначити, яка програма на передньому плані, тож режими можуть перемикатися за програмою в GNOME Wayland"]),
];

pub(super) const FRENCH: &[(&str, &str)] = &[
    ("GNOME focus", "Focus GNOME"),
    (
        "Use the Hex Focus Bridge GNOME extension to tell which application is in front, so Modes can switch by app on GNOME Wayland",
        "Utilisez l'extension GNOME Hex Focus Bridge pour savoir quelle application est au premier plan, afin que les modes changent selon l'application sous GNOME Wayland",
    ),
];

pub(super) const PORTUGUESE: &[(&str, &str)] = &[
    ("GNOME focus", "Foco do GNOME"),
    (
        "Use the Hex Focus Bridge GNOME extension to tell which application is in front, so Modes can switch by app on GNOME Wayland",
        "Use a extensão do GNOME Hex Focus Bridge para saber qual aplicativo está em primeiro plano, para que os modos mudem por aplicativo no GNOME Wayland",
    ),
];

pub(super) const RUSSIAN: &[(&str, &str)] = &[
    ("GNOME focus", "Фокус GNOME"),
    (
        "Use the Hex Focus Bridge GNOME extension to tell which application is in front, so Modes can switch by app on GNOME Wayland",
        "Используйте расширение GNOME Hex Focus Bridge, чтобы определить, какое приложение на переднем плане, чтобы режимы переключались по приложению в GNOME Wayland",
    ),
];

pub(super) const HUNGARIAN: &[(&str, &str)] = &[
    ("GNOME focus", "GNOME-fókusz"),
    (
        "Use the Hex Focus Bridge GNOME extension to tell which application is in front, so Modes can switch by app on GNOME Wayland",
        "A Hex Focus Bridge GNOME-kiterjesztéssel állapítja meg, melyik alkalmazás van előtérben, így a módok alkalmazásonként válthatnak GNOME Waylanden",
    ),
];

pub(super) const TURKISH: &[(&str, &str)] = &[
    ("GNOME focus", "GNOME odağı"),
    (
        "Use the Hex Focus Bridge GNOME extension to tell which application is in front, so Modes can switch by app on GNOME Wayland",
        "Hangi uygulamanın ön planda olduğunu belirlemek için Hex Focus Bridge GNOME uzantısını kullanır; böylece modlar GNOME Wayland'de uygulamaya göre değişebilir",
    ),
];
