//! 对照后备语言检查条目与占位变量。

use std::collections::{BTreeMap, BTreeSet};

use fluent_syntax::ast::{Expression, InlineExpression, Pattern};
use fluent_syntax::{ast, parser};

use crate::{I18nAssets, Language};

pub fn assert_consistent(assets: &dyn I18nAssets, domain: &str) {
    let expected = variables(assets, domain, Language::FALLBACK);
    assert!(!expected.is_empty(), "{domain}: no messages");
    for language in Language::ALL {
        if language == Language::FALLBACK {
            continue;
        }
        let actual = variables(assets, domain, language);
        let mut problems = Vec::new();
        for (id, names) in &expected {
            match actual.get(id) {
                None => problems.push(format!("missing `{id}`")),
                Some(other) if other != names => {
                    problems.push(format!("`{id}`: expected {names:?}, found {other:?}"));
                }
                Some(_) => {}
            }
        }
        problems.extend(
            actual
                .keys()
                .filter(|id| !expected.contains_key(*id))
                .map(|id| format!("extra `{id}`")),
        );
        assert!(
            problems.is_empty(),
            "{}/{domain}.ftl differs from {}:\n{}",
            language.tag(),
            Language::FALLBACK.tag(),
            problems.join("\n")
        );
    }
}

/// 各条目引用的变量。
#[expect(clippy::panic, reason = "跨 crate 的测试断言需报告出错的资源路径")]
fn variables(
    assets: &dyn I18nAssets,
    domain: &str,
    language: Language,
) -> BTreeMap<String, BTreeSet<String>> {
    let path = format!("{}/{domain}.ftl", language.tag());
    let files = assets.get_files(&path);
    let [file] = files.as_slice() else {
        panic!("expected exactly one {path}");
    };
    let text = str::from_utf8(file).unwrap_or_else(|e| panic!("{path}: {e}"));
    let resource = parser::parse(text).unwrap_or_else(|(_, errors)| panic!("{path}: {errors:?}"));
    let mut messages = BTreeMap::new();
    for entry in resource.body {
        let ast::Entry::Message(message) = entry else {
            continue;
        };
        let id = message.id.name;
        assert!(
            message.attributes.is_empty(),
            "{path}: attributes of {id} are not compared"
        );
        let mut names = BTreeSet::new();
        if let Some(value) = message.value {
            pattern_variables(&value, &mut names);
        }
        assert!(
            messages.insert(id.to_owned(), names).is_none(),
            "{path}: duplicate {id}"
        );
    }
    messages
}

fn pattern_variables(pattern: &Pattern<&str>, found: &mut BTreeSet<String>) {
    for element in &pattern.elements {
        if let ast::PatternElement::Placeable { expression } = element {
            expression_variables(expression, found);
        }
    }
}

fn expression_variables(expression: &Expression<&str>, found: &mut BTreeSet<String>) {
    match expression {
        Expression::Select { selector, variants } => {
            inline_variables(selector, found);
            for variant in variants {
                pattern_variables(&variant.value, found);
            }
        }
        Expression::Inline(inline) => inline_variables(inline, found),
    }
}

fn inline_variables(inline: &InlineExpression<&str>, found: &mut BTreeSet<String>) {
    match inline {
        InlineExpression::VariableReference { id } => {
            found.insert(id.name.to_owned());
        }
        InlineExpression::FunctionReference { arguments, .. }
        | InlineExpression::TermReference {
            arguments: Some(arguments),
            ..
        } => {
            for argument in arguments
                .positional
                .iter()
                .chain(arguments.named.iter().map(|a| &a.value))
            {
                inline_variables(argument, found);
            }
        }
        InlineExpression::Placeable { expression } => expression_variables(expression, found),
        _ => {}
    }
}
