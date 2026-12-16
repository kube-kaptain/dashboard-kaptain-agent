//! Label selectors: whether a set of labels is selected.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use std::collections::BTreeMap;

pub type Labels = BTreeMap<String, String>;

/// A Service's selector: every key must be there with that value. An empty
/// selector selects nothing, as a Service with no selector has no pods.
pub fn selected_by_map(selector: &Labels, labels: &Labels) -> bool {
    !selector.is_empty() && selector.iter().all(|(key, value)| labels.get(key) == Some(value))
}

/// A full label selector, as a NetworkPolicy uses. An empty one selects
/// everything.
pub fn selected_by(selector: &LabelSelector, labels: &Labels) -> bool {
    if let Some(wanted) = &selector.match_labels {
        if !wanted.iter().all(|(key, value)| labels.get(key) == Some(value)) {
            return false;
        }
    }
    for requirement in selector.match_expressions.iter().flatten() {
        let found = labels.get(&requirement.key);
        let values = requirement.values.as_deref().unwrap_or(&[]);
        let holds = match requirement.operator.as_str() {
            "In" => found.is_some_and(|value| values.contains(value)),
            "NotIn" => !found.is_some_and(|value| values.contains(value)),
            "Exists" => found.is_some(),
            "DoesNotExist" => found.is_none(),
            // An operator this does not know cannot be said to hold.
            _ => false,
        };
        if !holds {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelectorRequirement;

    fn labels(pairs: &[(&str, &str)]) -> Labels {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn a_map_selects_what_has_every_pair() {
        let pod = labels(&[("app", "shop-web"), ("tier", "front")]);
        assert!(selected_by_map(&labels(&[("app", "shop-web")]), &pod));
        assert!(!selected_by_map(&labels(&[("app", "shop-api")]), &pod));
        assert!(!selected_by_map(&labels(&[]), &pod));
    }

    #[test]
    fn an_empty_selector_selects_everything() {
        assert!(selected_by(&LabelSelector::default(), &labels(&[("app", "anything")])));
    }

    #[test]
    fn expressions() {
        let pod = labels(&[("app", "shop-web")]);
        let with = |operator: &str, values: Option<Vec<&str>>| LabelSelector {
            match_labels: None,
            match_expressions: Some(vec![LabelSelectorRequirement {
                key: "app".to_string(),
                operator: operator.to_string(),
                values: values.map(|v| v.into_iter().map(str::to_string).collect()),
            }]),
        };
        assert!(selected_by(&with("In", Some(vec!["shop-web", "shop-api"])), &pod));
        assert!(!selected_by(&with("NotIn", Some(vec!["shop-web"])), &pod));
        assert!(selected_by(&with("Exists", None), &pod));
        assert!(!selected_by(&with("DoesNotExist", None), &pod));
    }
}
