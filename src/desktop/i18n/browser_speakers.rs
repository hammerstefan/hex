//! Labs › Browser speaker names strings: the Labs card title and summary.
//!
//! Not yet reviewed by native speakers, like their neighbouring tables.

/// Columns: Polish, Chinese (Simplified), Japanese, German, Spanish, Ukrainian.
#[rustfmt::skip]
pub(super) const TRANSLATIONS: &[(&str, [&str; 6])] = &[
    ("Browser speaker names", ["Nazwy mówców w przeglądarce", "浏览器中的说话人姓名", "ブラウザでの話者名", "Sprechernamen im Browser", "Nombres de hablantes en el navegador", "Імена мовців у браузері"]),
    ("Name remote speakers in browser calls from a manually installed Chromium extension", ["Nazywaj zdalnych mówców w rozmowach w przeglądarce na podstawie ręcznie zainstalowanego rozszerzenia Chromium", "根据手动安装的 Chromium 扩展，为浏览器通话中的远程说话人命名", "手動でインストールした Chromium 拡張機能から、ブラウザ通話のリモート話者に名前を付けます", "Benennt entfernte Sprecher in Browser-Anrufen anhand einer manuell installierten Chromium-Erweiterung", "Pone nombre a los hablantes remotos en llamadas del navegador mediante una extensión de Chromium instalada manualmente", "Називає віддалених мовців у дзвінках у браузері за допомогою вручну встановленого розширення Chromium"]),
];

pub(super) const FRENCH: &[(&str, &str)] = &[
    (
        "Browser speaker names",
        "Noms des intervenants dans le navigateur",
    ),
    (
        "Name remote speakers in browser calls from a manually installed Chromium extension",
        "Nommez les intervenants distants des appels dans le navigateur grâce à une extension Chromium installée manuellement",
    ),
];

pub(super) const PORTUGUESE: &[(&str, &str)] = &[
    ("Browser speaker names", "Nomes de quem fala no navegador"),
    (
        "Name remote speakers in browser calls from a manually installed Chromium extension",
        "Dê nome a quem fala remotamente em chamadas no navegador com uma extensão do Chromium instalada manualmente",
    ),
];

pub(super) const RUSSIAN: &[(&str, &str)] = &[
    ("Browser speaker names", "Имена говорящих в браузере"),
    (
        "Name remote speakers in browser calls from a manually installed Chromium extension",
        "Называет удалённых говорящих в звонках в браузере с помощью вручную установленного расширения Chromium",
    ),
];

pub(super) const HUNGARIAN: &[(&str, &str)] = &[
    ("Browser speaker names", "Beszélők neve a böngészőben"),
    (
        "Name remote speakers in browser calls from a manually installed Chromium extension",
        "Megnevezi a távoli beszélőket a böngészős hívásokban egy kézzel telepített Chromium-kiterjesztés alapján",
    ),
];

pub(super) const TURKISH: &[(&str, &str)] = &[
    ("Browser speaker names", "Tarayıcıda konuşmacı adları"),
    (
        "Name remote speakers in browser calls from a manually installed Chromium extension",
        "Tarayıcı görüşmelerinde uzak konuşmacıları elle yüklenen bir Chromium uzantısından adlandırın",
    ),
];
