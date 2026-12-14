use anyhow::{Context, Result, anyhow, bail};
use kdl::{KdlDocument, KdlNode, KdlValue};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MetricStat {
    Mean,
    Median,
    Percentile(u8),
    Min,
    Max,
}

impl MetricStat {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "mean" => Ok(Self::Mean),
            "median" => Ok(Self::Median),
            "min" => Ok(Self::Min),
            "max" => Ok(Self::Max),
            _ if value.starts_with('p') => {
                let percentile: u8 = value[1..].parse().context("invalid percentile statistic")?;
                if percentile > 100 {
                    bail!("percentile statistic must be between p00 and p100");
                }
                Ok(Self::Percentile(percentile))
            }
            _ => bail!("unknown metric statistic `{value}`"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Comparator {
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    Equal,
    NotEqual,
}

impl Comparator {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "<" => Ok(Self::Less),
            "<=" => Ok(Self::LessOrEqual),
            ">" => Ok(Self::Greater),
            ">=" => Ok(Self::GreaterOrEqual),
            "==" | "=" => Ok(Self::Equal),
            "!=" => Ok(Self::NotEqual),
            _ => bail!("unknown comparator `{value}`"),
        }
    }

    pub fn compare(&self, left: f64, right: f64) -> bool {
        match self {
            Self::Less => left < right,
            Self::LessOrEqual => left <= right,
            Self::Greater => left > right,
            Self::GreaterOrEqual => left >= right,
            Self::Equal => left == right,
            Self::NotEqual => left != right,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricConstraint {
    pub id: String,
    pub metric: String,
    pub statistic: MetricStat,
    pub op: Comparator,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BoolExpr {
    Accept,
    Constraint(String),
    And(Box<Self>, Box<Self>),
    Or(Box<Self>, Box<Self>),
    Not(Box<Self>),
}

impl BoolExpr {
    pub fn evaluate(&self, outcomes: &HashMap<String, bool>) -> Result<bool> {
        match self {
            Self::Accept => Ok(true),
            Self::Constraint(id) => outcomes
                .get(id)
                .copied()
                .ok_or_else(|| anyhow!("unknown constraint `{id}` in gate expression")),
            Self::And(left, right) => Ok(left.evaluate(outcomes)? && right.evaluate(outcomes)?),
            Self::Or(left, right) => Ok(left.evaluate(outcomes)? || right.evaluate(outcomes)?),
            Self::Not(inner) => Ok(!inner.evaluate(outcomes)?),
        }
    }

    pub fn referenced_constraints(&self) -> Vec<&str> {
        match self {
            Self::Accept => Vec::new(),
            Self::Constraint(id) => vec![id.as_str()],
            Self::And(left, right) | Self::Or(left, right) => left
                .referenced_constraints()
                .into_iter()
                .chain(right.referenced_constraints())
                .collect(),
            Self::Not(inner) => inner.referenced_constraints(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetricDirection {
    HigherIsBetter,
    LowerIsBetter,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricWeight {
    pub metric: String,
    pub statistic: MetricStat,
    pub weight: f64,
    pub low: f64,
    pub high: f64,
    pub direction: MetricDirection,
}

impl MetricWeight {
    pub fn normalize(&self, raw: f64) -> f64 {
        if self.high == self.low {
            return 0.0;
        }
        let normalized = ((raw - self.low) / (self.high - self.low)).clamp(0.0, 1.0) * 100.0;
        match self.direction {
            MetricDirection::HigherIsBetter => normalized,
            MetricDirection::LowerIsBetter => 100.0 - normalized,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequirementStrength {
    Required,
    Preferred,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FidelityRequirement {
    pub dimension: String,
    pub class: String,
    pub strength: RequirementStrength,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SizeReductionPolicy {
    pub percent: Option<f64>,
    pub bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityProfile {
    pub name: String,
    pub constraints: Vec<MetricConstraint>,
    pub gate: BoolExpr,
    pub weights: Vec<MetricWeight>,
    pub fidelity: Vec<FidelityRequirement>,
    pub size_reduction: SizeReductionPolicy,
}

impl QualityProfile {
    pub fn parse(text: &str) -> Result<Self> {
        let document: KdlDocument = text.parse().context("parsing KDL profile")?;
        let profile_node = document
            .nodes()
            .iter()
            .find(|node| node.name().value() == "profile")
            .ok_or_else(|| anyhow!("profile document has no `profile` node"))?;
        let name = string_arg(profile_node, 0, "profile name")?;
        let mut constraints = Vec::new();
        let mut gate = None;
        let mut weights = Vec::new();
        let mut fidelity = Vec::new();
        let mut size_reduction = SizeReductionPolicy::default();

        let nodes: Vec<&KdlNode> = if let Some(children) = profile_node.children() {
            children.nodes().iter().collect()
        } else {
            document
                .nodes()
                .iter()
                .filter(|node| node.name().value() != "profile")
                .collect()
        };

        for node in nodes {
            match node.name().value() {
                "constraint" => constraints.push(parse_constraint(node)?),
                "gate" => {
                    let expression = string_arg(node, 0, "gate expression")?;
                    gate = Some(BoolExprParser::new(&expression).parse()?);
                }
                "weight" => weights.push(parse_weight(node)?),
                "fidelity" => fidelity.push(parse_fidelity(node)?),
                "size_reduction" => size_reduction = parse_size_reduction(node)?,
                other => bail!("unknown profile node `{other}`"),
            }
        }

        let gate = gate.unwrap_or_else(|| {
            let mut iter = constraints.iter();
            match (iter.next(), iter.next()) {
                (None, _) => BoolExpr::Accept,
                (Some(first), None) => BoolExpr::Constraint(first.id.clone()),
                (Some(first), Some(second)) => {
                    let mut expr = BoolExpr::And(
                        Box::new(BoolExpr::Constraint(first.id.clone())),
                        Box::new(BoolExpr::Constraint(second.id.clone())),
                    );
                    for constraint in iter {
                        expr = BoolExpr::And(
                            Box::new(expr),
                            Box::new(BoolExpr::Constraint(constraint.id.clone())),
                        );
                    }
                    expr
                }
            }
        });

        let mut unique_ids = std::collections::HashSet::new();
        for constraint in &constraints {
            if !unique_ids.insert(constraint.id.as_str()) {
                bail!("duplicate constraint id `{}`", constraint.id);
            }
        }
        for metric in constraints
            .iter()
            .map(|constraint| constraint.metric.as_str())
            .chain(weights.iter().map(|weight| weight.metric.as_str()))
        {
            if !matches!(
                metric,
                "ssimulacra2" | "butteraugli" | "butteraugli_max" | "butteraugli_pnorm"
            ) {
                bail!("unknown metric `{metric}`");
            }
        }
        let ids = unique_ids;
        for referenced in gate.referenced_constraints() {
            if !ids.contains(referenced) {
                bail!("gate references unknown constraint `{referenced}`");
            }
        }

        Ok(Self {
            name,
            constraints,
            gate,
            weights,
            fidelity,
            size_reduction,
        })
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("reading profile {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("parsing profile {}", path.display()))
    }

    pub fn default_text() -> &'static str {
        r##"profile "default" {
  constraint "ssim_mean" metric="ssimulacra2" statistic="mean" op=">=" value=95.0
  constraint "ssim_p05" metric="ssimulacra2" statistic="p05" op=">=" value=92.0
  constraint "butter_max" metric="butteraugli" statistic="max" op="<=" value=1.0
  gate "ssim_mean and ssim_p05 and butter_max"
  fidelity "chroma" class="full-chroma" requirement="preferred"
  size_reduction percent=5.0
}
"##
    }

    pub fn weighted_score(&self, values: &BTreeMap<(String, MetricStat), f64>) -> Option<f64> {
        if self.weights.is_empty() {
            return None;
        }
        let mut total_weight = 0.0;
        let mut total = 0.0;
        for weighted in &self.weights {
            let key = (weighted.metric.clone(), weighted.statistic.clone());
            let raw = values.get(&key)?;
            total += weighted.normalize(*raw) * weighted.weight;
            total_weight += weighted.weight;
        }
        (total_weight > 0.0).then_some(total / total_weight)
    }
}

fn parse_constraint(node: &KdlNode) -> Result<MetricConstraint> {
    Ok(MetricConstraint {
        id: string_arg(node, 0, "constraint id")?,
        metric: string_prop(node, "metric")?,
        statistic: MetricStat::parse(&string_prop(node, "statistic")?)?,
        op: Comparator::parse(&string_prop(node, "op")?)?,
        value: number_prop(node, "value")?,
    })
}

fn parse_weight(node: &KdlNode) -> Result<MetricWeight> {
    let direction = match string_prop(node, "direction")?.as_str() {
        "higher" | "higher_is_better" => MetricDirection::HigherIsBetter,
        "lower" | "lower_is_better" => MetricDirection::LowerIsBetter,
        other => bail!("unknown metric direction `{other}`"),
    };
    Ok(MetricWeight {
        metric: string_arg(node, 0, "weighted metric")?,
        statistic: MetricStat::parse(&string_prop(node, "statistic")?)?,
        weight: number_prop(node, "weight")?,
        low: number_prop(node, "low")?,
        high: number_prop(node, "high")?,
        direction,
    })
}

fn parse_fidelity(node: &KdlNode) -> Result<FidelityRequirement> {
    let strength = match string_prop(node, "requirement")?.as_str() {
        "required" => RequirementStrength::Required,
        "preferred" => RequirementStrength::Preferred,
        other => bail!("unknown fidelity requirement `{other}`"),
    };
    Ok(FidelityRequirement {
        dimension: string_arg(node, 0, "fidelity dimension")?,
        class: string_prop(node, "class")?,
        strength,
    })
}

fn parse_size_reduction(node: &KdlNode) -> Result<SizeReductionPolicy> {
    let percent = optional_number_prop(node, "percent")?;
    let bytes = optional_number_prop(node, "bytes")?.map(|value| value as u64);
    if percent.is_none() && bytes.is_none() {
        bail!("size_reduction needs `percent` or `bytes`");
    }
    Ok(SizeReductionPolicy { percent, bytes })
}

fn string_arg(node: &KdlNode, index: usize, description: &str) -> Result<String> {
    node.get(index)
        .and_then(KdlValue::as_string)
        .map(str::to_string)
        .ok_or_else(|| {
            anyhow!(
                "{} `{}` needs a string argument",
                node.name().value(),
                description
            )
        })
}

fn string_prop(node: &KdlNode, key: &str) -> Result<String> {
    node.get(key)
        .and_then(KdlValue::as_string)
        .map(str::to_string)
        .ok_or_else(|| {
            anyhow!(
                "node `{}` needs string property `{key}`",
                node.name().value()
            )
        })
}

fn number_prop(node: &KdlNode, key: &str) -> Result<f64> {
    optional_number_prop(node, key)?.ok_or_else(|| {
        anyhow!(
            "node `{}` needs numeric property `{key}`",
            node.name().value()
        )
    })
}

fn optional_number_prop(node: &KdlNode, key: &str) -> Result<Option<f64>> {
    let Some(value) = node.get(key) else {
        return Ok(None);
    };
    if let Some(float) = value.as_float() {
        return Ok(Some(float));
    }
    if let Some(integer) = value.as_integer() {
        return Ok(Some(integer as f64));
    }
    bail!(
        "property `{key}` on `{}` must be numeric",
        node.name().value()
    )
}

struct BoolExprParser<'a> {
    tokens: Vec<&'a str>,
    position: usize,
}

impl<'a> BoolExprParser<'a> {
    fn new(input: &'a str) -> Self {
        let mut tokens = Vec::new();
        let mut start = None;
        for (index, character) in input.char_indices() {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.') {
                if start.is_none() {
                    start = Some(index);
                }
            } else {
                if let Some(begin) = start.take() {
                    tokens.push(&input[begin..index]);
                }
                if matches!(character, '(' | ')' | '!') {
                    tokens.push(&input[index..index + character.len_utf8()]);
                }
            }
        }
        if let Some(begin) = start {
            tokens.push(&input[begin..]);
        }
        Self {
            tokens,
            position: 0,
        }
    }

    fn parse(mut self) -> Result<BoolExpr> {
        let expression = self.parse_or()?;
        if self.position != self.tokens.len() {
            bail!(
                "unexpected token `{}` in gate expression",
                self.tokens[self.position]
            );
        }
        Ok(expression)
    }

    fn parse_or(&mut self) -> Result<BoolExpr> {
        let mut expression = self.parse_and()?;
        while self.consume("or") {
            expression = BoolExpr::Or(Box::new(expression), Box::new(self.parse_and()?));
        }
        Ok(expression)
    }

    fn parse_and(&mut self) -> Result<BoolExpr> {
        let mut expression = self.parse_not()?;
        while self.consume("and") {
            expression = BoolExpr::And(Box::new(expression), Box::new(self.parse_not()?));
        }
        Ok(expression)
    }

    fn parse_not(&mut self) -> Result<BoolExpr> {
        if self.consume("not") || self.consume("!") {
            return Ok(BoolExpr::Not(Box::new(self.parse_not()?)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<BoolExpr> {
        if self.consume("(") {
            let expression = self.parse_or()?;
            if !self.consume(")") {
                bail!("missing closing parenthesis in gate expression");
            }
            return Ok(expression);
        }
        let token = self
            .tokens
            .get(self.position)
            .copied()
            .ok_or_else(|| anyhow!("unexpected end of gate expression"))?;
        self.position += 1;
        if matches!(token, "and" | "or" | "not" | ")") {
            bail!("unexpected token `{token}` in gate expression");
        }
        Ok(BoolExpr::Constraint(token.to_string()))
    }

    fn consume(&mut self, expected: &str) -> bool {
        if self.tokens.get(self.position) == Some(&expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_profile_parses() {
        let profile = QualityProfile::parse(QualityProfile::default_text()).unwrap();
        assert_eq!(profile.name, "default");
        assert_eq!(profile.constraints.len(), 3);
        assert_eq!(profile.size_reduction.percent, Some(5.0));
    }

    #[test]
    fn boolean_expression_supports_precedence() {
        let expression = BoolExprParser::new("a or b and not c").parse().unwrap();
        let outcomes = HashMap::from([
            ("a".to_string(), false),
            ("b".to_string(), true),
            ("c".to_string(), false),
        ]);
        assert!(expression.evaluate(&outcomes).unwrap());
    }

    #[test]
    fn symbolic_negation_is_not_dropped() {
        let expression = BoolExprParser::new("!a").parse().unwrap();
        let outcomes = HashMap::from([("a".to_string(), false)]);
        assert!(expression.evaluate(&outcomes).unwrap());
    }

    #[test]
    fn duplicate_constraint_ids_are_rejected() {
        let result = QualityProfile::parse(
            r##"profile "bad" {
  constraint "same" metric="ssimulacra2" statistic="mean" op=">=" value=90.0
  constraint "same" metric="ssimulacra2" statistic="min" op=">=" value=80.0
}"##,
        );
        assert!(result.is_err());
    }

    #[test]
    fn unknown_metrics_are_rejected() {
        let result = QualityProfile::parse(
            r##"profile "bad" {
  constraint "bad" metric="unknown" statistic="mean" op=">=" value=1.0
}"##,
        );
        assert!(result.is_err());
        let result = QualityProfile::parse(
            r##"profile "bad" {
  weight "unknown" statistic="mean" weight=1.0 low=0.0 high=1.0 direction="higher"
}"##,
        );
        assert!(result.is_err());
    }

    #[test]
    fn weighted_only_profile_uses_accepting_gate() {
        let profile = QualityProfile::parse(
            r##"profile "weighted" {
  weight "ssimulacra2" statistic="mean" weight=1.0 low=80.0 high=100.0 direction="higher"
}"##,
        )
        .unwrap();
        assert!(profile.constraints.is_empty());
        assert!(profile.gate.evaluate(&HashMap::new()).unwrap());
    }

    #[test]
    fn weighted_metrics_are_normalized() {
        let weight = MetricWeight {
            metric: "butteraugli".into(),
            statistic: MetricStat::Mean,
            weight: 1.0,
            low: 0.0,
            high: 2.0,
            direction: MetricDirection::LowerIsBetter,
        };
        assert_eq!(weight.normalize(0.0), 100.0);
        assert_eq!(weight.normalize(2.0), 0.0);
    }
}
