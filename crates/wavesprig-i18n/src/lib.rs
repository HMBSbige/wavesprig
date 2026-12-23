#![forbid(unsafe_code)]

//! 按偏好协商界面语言，加载各 crate 自带的 Fluent 资源。

use i18n_embed::unic_langid::LanguageIdentifier;
use i18n_embed::{I18nAssets, LanguageLoader};

pub use i18n_embed::fluent::FluentLanguageLoader;

#[cfg(feature = "testing")]
pub mod testing;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    English,
    SimplifiedChinese,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::English, Self::SimplifiedChinese];
    pub const FALLBACK: Self = Self::English;

    /// BCP-47 标签，也是文案目录名。
    pub const fn tag(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::SimplifiedChinese => "zh-CN",
        }
    }

    /// 语言自身的名称，以该语言书写，不随界面语言翻译。
    pub const fn native_name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::SimplifiedChinese => "简体中文",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|language| language.tag().eq_ignore_ascii_case(tag))
    }

    /// 只比较主语言，按偏好顺序取首个匹配；无匹配时用英文。
    pub fn negotiate<S: AsRef<str>>(preferred: impl IntoIterator<Item = S>) -> Self {
        fn primary(tag: &str) -> &str {
            tag.split_once(['-', '_']).map_or(tag, |(lang, _)| lang)
        }

        preferred
            .into_iter()
            .find_map(|tag| {
                let wanted = primary(tag.as_ref());
                Self::ALL
                    .into_iter()
                    .find(|language| primary(language.tag()).eq_ignore_ascii_case(wanted))
            })
            .unwrap_or(Self::FALLBACK)
    }

    #[expect(clippy::expect_used, reason = "标签来自 Language::tag 的固定字面量")]
    fn identifier(self) -> LanguageIdentifier {
        self.tag()
            .parse()
            .expect("supported language tags are valid")
    }
}

// 界面字体缺少双向隔离符的字形，插入后会显示成方框。
#[expect(
    clippy::expect_used,
    reason = "各域的测试验证内嵌后备资源；缺失时无法构造界面"
)]
pub fn loader(assets: &dyn I18nAssets, domain: &str, language: Language) -> FluentLanguageLoader {
    let loader = FluentLanguageLoader::new(domain, Language::FALLBACK.identifier());
    loader
        .load_languages(assets, &[language.identifier()])
        .expect("the fallback language file is embedded");
    loader.set_use_isolating(false);
    loader
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiates_by_primary_subtag_in_order() {
        use Language::{English, SimplifiedChinese};
        assert_eq!(
            Language::negotiate(["zh-Hant-TW", "en-US"]),
            SimplifiedChinese
        );
        assert_eq!(Language::negotiate(["ZH_sg"]), SimplifiedChinese);
        assert_eq!(Language::negotiate(["fr-FR", "en-GB", "zh-CN"]), English);
        assert_eq!(Language::negotiate(["fr-FR", "zh"]), SimplifiedChinese);
        assert_eq!(Language::negotiate(["fr-FR", "ja"]), English);
        assert_eq!(Language::negotiate(["", "zhx"]), English);
        assert_eq!(Language::negotiate(Vec::<String>::new()), English);
    }

    #[test]
    fn fixed_language_uses_exact_tag() {
        assert_eq!(
            Language::from_tag("ZH-cn"),
            Some(Language::SimplifiedChinese)
        );
        assert_eq!(Language::from_tag("zh"), None);
    }
}
