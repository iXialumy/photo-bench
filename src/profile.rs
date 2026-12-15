use crate::conversion::write_file_atomically;
use anyhow::{Context, Result, anyhow, bail};
use kdl::{KdlDocument, KdlNode, KdlValue};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

pub const KNOWN_METRICS: &[&str] = &[
    "ssimulacra2",
    "butteraugli",
    "butteraugli_max",
    "butteraugli_pnorm",
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MetricStat {
    Mean,
    Median,
    Percentile(u8),
    Min,
    Max,
}

impl MetricStat {
    pub fn parse(value: &str) -> Result<Self> {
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

impl fmt::Display for MetricStat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mean => f.write_str("mean"),
            Self::Median => f.write_str("median"),
            Self::Percentile(percentile) => write!(f, "p{percentile:02}"),
            Self::Min => f.write_str("min"),
            Self::Max => f.write_str("max"),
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
    pub const ALL: &[Self] = &[
        Self::GreaterOrEqual,
        Self::Greater,
        Self::LessOrEqual,
        Self::Less,
        Self::Equal,
        Self::NotEqual,
    ];

    pub fn parse(value: &str) -> Result<Self> {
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

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Less => "<",
            Self::LessOrEqual => "<=",
            Self::Greater => ">",
            Self::GreaterOrEqual => ">=",
            Self::Equal => "==",
            Self::NotEqual => "!=",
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

impl fmt::Display for Comparator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    pub fn parse(input: &str) -> Result<Self> {
        BoolExprParser::new(input).parse()
    }

    pub fn all_and<S: AsRef<str>>(ids: &[S]) -> Self {
        let mut iter = ids.iter();
        match (iter.next(), iter.next()) {
            (None, _) => Self::Accept,
            (Some(first), None) => Self::Constraint(first.as_ref().to_string()),
            (Some(first), Some(second)) => {
                let mut expr = Self::And(
                    Box::new(Self::Constraint(first.as_ref().to_string())),
                    Box::new(Self::Constraint(second.as_ref().to_string())),
                );
                for id in iter {
                    expr = Self::And(
                        Box::new(expr),
                        Box::new(Self::Constraint(id.as_ref().to_string())),
                    );
                }
                expr
            }
        }
    }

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

    fn fmt_with_precedence(&self, f: &mut fmt::Formatter<'_>, parent_prec: u8) -> fmt::Result {
        match self {
            Self::Accept => Ok(()),
            Self::Constraint(id) => f.write_str(id),
            Self::Not(inner) => {
                f.write_str("not ")?;
                inner.fmt_with_precedence(f, 3)
            }
            Self::And(left, right) => {
                if parent_prec > 2 {
                    f.write_str("(")?;
                }
                left.fmt_with_precedence(f, 2)?;
                f.write_str(" and ")?;
                right.fmt_with_precedence(f, 2)?;
                if parent_prec > 2 {
                    f.write_str(")")?;
                }
                Ok(())
            }
            Self::Or(left, right) => {
                if parent_prec > 1 {
                    f.write_str("(")?;
                }
                left.fmt_with_precedence(f, 1)?;
                f.write_str(" or ")?;
                right.fmt_with_precedence(f, 1)?;
                if parent_prec > 1 {
                    f.write_str(")")?;
                }
                Ok(())
            }
        }
    }
}

impl fmt::Display for BoolExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.fmt_with_precedence(f, 0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetricDirection {
    HigherIsBetter,
    LowerIsBetter,
}

impl MetricDirection {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::HigherIsBetter => "higher",
            Self::LowerIsBetter => "lower",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequirementStrength {
    Required,
    Preferred,
}

impl RequirementStrength {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Preferred => "preferred",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FidelityRequirement {
    pub dimension: String,
    pub class: String,
    pub strength: RequirementStrength,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SizeReductionPolicy {
    pub percent: Option<f64>,
    pub bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
            let ids: Vec<&str> = constraints.iter().map(|c| c.id.as_str()).collect();
            BoolExpr::all_and(&ids)
        });

        let profile = Self {
            name,
            constraints,
            gate,
            weights,
            fidelity,
            size_reduction,
        };
        profile.validate()?;
        Ok(profile)
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            bail!("profile name must not be empty");
        }
        let mut unique_ids = std::collections::HashSet::new();
        for constraint in &self.constraints {
            validate_constraint_id(&constraint.id)?;
            if !unique_ids.insert(constraint.id.as_str()) {
                bail!("duplicate constraint id `{}`", constraint.id);
            }
            if !constraint.value.is_finite() {
                bail!("constraint `{}` value must be finite", constraint.id);
            }
        }
        for metric in self
            .constraints
            .iter()
            .map(|constraint| constraint.metric.as_str())
            .chain(self.weights.iter().map(|weight| weight.metric.as_str()))
        {
            if !KNOWN_METRICS.contains(&metric) {
                bail!("unknown metric `{metric}`");
            }
        }
        for weight in &self.weights {
            if !weight.weight.is_finite() || weight.weight <= 0.0 {
                bail!(
                    "weight for `{}` must be a positive finite number",
                    weight.metric
                );
            }
            if !weight.low.is_finite() || !weight.high.is_finite() || weight.low == weight.high {
                bail!(
                    "weight anchors for `{}` must be finite and distinct",
                    weight.metric
                );
            }
        }
        for referenced in self.gate.referenced_constraints() {
            if !unique_ids.contains(referenced) {
                bail!("gate references unknown constraint `{referenced}`");
            }
        }
        for requirement in &self.fidelity {
            if requirement.dimension.trim().is_empty() {
                bail!("fidelity dimension must not be empty");
            }
            if requirement.class.trim().is_empty() {
                bail!("fidelity class must not be empty");
            }
        }
        if let Some(percent) = self.size_reduction.percent
            && (!percent.is_finite() || percent < 0.0)
        {
            bail!("size_reduction percent must be a non-negative finite number");
        }
        Ok(())
    }

    pub fn default_named(name: &str) -> Self {
        let mut profile =
            Self::parse(Self::default_text()).expect("built-in default profile must parse");
        profile.name = name.to_string();
        profile
    }

    pub fn to_kdl(&self) -> Result<String> {
        self.validate()?;
        let mut out = format!("profile {} {{\n", kdl_string(&self.name));
        for constraint in &self.constraints {
            out.push_str(&format!(
                "  constraint {} metric={} statistic={} op={} value={}\n",
                kdl_string(&constraint.id),
                kdl_string(&constraint.metric),
                kdl_string(&constraint.statistic.to_string()),
                kdl_string(constraint.op.as_str()),
                format_kdl_float(constraint.value),
            ));
        }
        if self.gate != BoolExpr::Accept {
            out.push_str(&format!("  gate {}\n", kdl_string(&self.gate.to_string())));
        }
        for weight in &self.weights {
            out.push_str(&format!(
                "  weight {} statistic={} weight={} low={} high={} direction={}\n",
                kdl_string(&weight.metric),
                kdl_string(&weight.statistic.to_string()),
                format_kdl_float(weight.weight),
                format_kdl_float(weight.low),
                format_kdl_float(weight.high),
                kdl_string(weight.direction.as_str()),
            ));
        }
        for requirement in &self.fidelity {
            out.push_str(&format!(
                "  fidelity {} class={} requirement={}\n",
                kdl_string(&requirement.dimension),
                kdl_string(&requirement.class),
                kdl_string(requirement.strength.as_str()),
            ));
        }
        if self.size_reduction.percent.is_some() || self.size_reduction.bytes.is_some() {
            out.push_str("  size_reduction");
            if let Some(percent) = self.size_reduction.percent {
                out.push_str(&format!(" percent={}", format_kdl_float(percent)));
            }
            if let Some(bytes) = self.size_reduction.bytes {
                out.push_str(&format!(" bytes={bytes}"));
            }
            out.push('\n');
        }
        out.push_str("}\n");
        Self::parse(&out).context("re-parsing serialized KDL profile")?;
        Ok(out)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        let text = self.to_kdl()?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating profiles directory {}", parent.display()))?;
        }
        write_file_atomically(path, text.as_bytes())
            .with_context(|| format!("writing profile {}", path.display()))?;
        Ok(())
    }

    pub fn save(&self, profiles_dir: &Path) -> Result<PathBuf> {
        validate_profile_name(&self.name)?;
        let path = profiles_dir.join(format!("{}.kdl", self.name));
        self.save_to_path(&path)?;
        Ok(path)
    }

    pub fn list_profile_names(profiles_dir: &Path) -> Result<Vec<String>> {
        if !profiles_dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(profiles_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "kdl")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            {
                names.push(stem.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    pub fn delete_profile(profiles_dir: &Path, name: &str) -> Result<PathBuf> {
        validate_profile_name(name)?;
        let path = profiles_dir.join(format!("{name}.kdl"));
        if !path.is_file() {
            bail!("quality profile {} not found", path.display());
        }
        fs::remove_file(&path).with_context(|| format!("removing profile {}", path.display()))?;
        Ok(path)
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
    unexpected: Option<char>,
}

impl<'a> BoolExprParser<'a> {
    fn new(input: &'a str) -> Self {
        let mut tokens = Vec::new();
        let mut start = None;
        let mut unexpected = None;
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
                } else if !character.is_whitespace() && unexpected.is_none() {
                    unexpected = Some(character);
                }
            }
        }
        if let Some(begin) = start {
            tokens.push(&input[begin..]);
        }
        Self {
            tokens,
            position: 0,
            unexpected,
        }
    }

    fn parse(mut self) -> Result<BoolExpr> {
        if let Some(ch) = self.unexpected {
            bail!("unexpected character `{ch}` in gate expression");
        }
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

pub fn validate_profile_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('.')
        || name.contains("..")
        || !name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        bail!(
            "profile name `{name}` must use only letters, digits, `-`, `_`, or `.` (not leading `.` or `..`)"
        );
    }
    Ok(())
}

pub fn validate_constraint_id(id: &str) -> Result<()> {
    if id.is_empty()
        || matches!(id, "and" | "or" | "not")
        || !id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        bail!(
            "constraint id `{id}` must be non-empty, not `and`/`or`/`not`, and use only letters, digits, `_`, `-`, or `.`"
        );
    }
    Ok(())
}

fn kdl_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn format_kdl_float(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.1}")
    } else {
        value.to_string()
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
    fn unexpected_characters_in_gate_expression_are_rejected() {
        assert!(BoolExpr::parse("a and ~b").is_err());
        assert!(BoolExpr::parse("a && b").is_err());
        assert!(BoolExpr::parse("a | b").is_err());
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

    #[test]
    fn kdl_round_trip_preserves_full_profile() {
        let profile = QualityProfile {
            name: "archive-high".into(),
            constraints: vec![
                MetricConstraint {
                    id: "ssim_mean".into(),
                    metric: "ssimulacra2".into(),
                    statistic: MetricStat::Mean,
                    op: Comparator::GreaterOrEqual,
                    value: 95.0,
                },
                MetricConstraint {
                    id: "ssim_p05".into(),
                    metric: "ssimulacra2".into(),
                    statistic: MetricStat::Percentile(5),
                    op: Comparator::GreaterOrEqual,
                    value: 92.5,
                },
                MetricConstraint {
                    id: "butter_max".into(),
                    metric: "butteraugli".into(),
                    statistic: MetricStat::Max,
                    op: Comparator::LessOrEqual,
                    value: 1.0,
                },
            ],
            gate: BoolExpr::parse("(ssim_mean or ssim_p05) and not butter_max").unwrap(),
            weights: vec![MetricWeight {
                metric: "ssimulacra2".into(),
                statistic: MetricStat::Mean,
                weight: 0.7,
                low: 80.0,
                high: 100.0,
                direction: MetricDirection::HigherIsBetter,
            }],
            fidelity: vec![FidelityRequirement {
                dimension: "chroma".into(),
                class: "full-chroma".into(),
                strength: RequirementStrength::Required,
            }],
            size_reduction: SizeReductionPolicy {
                percent: Some(5.0),
                bytes: Some(1024),
            },
        };
        let rendered = profile.to_kdl().unwrap();
        let reparsed = QualityProfile::parse(&rendered).unwrap();
        assert_eq!(reparsed, profile);
    }

    #[test]
    fn default_profile_round_trips_identically() {
        let profile = QualityProfile::parse(QualityProfile::default_text()).unwrap();
        assert_eq!(profile.to_kdl().unwrap(), QualityProfile::default_text());
    }

    #[test]
    fn profile_with_spaces_in_name_parses_and_validates() {
        let profile = QualityProfile::parse(
            r##"profile "Family Archive" {
  constraint "ssim_mean" metric="ssimulacra2" statistic="mean" op=">=" value=95.0
}"##,
        )
        .unwrap();
        assert_eq!(profile.name, "Family Archive");
        assert!(profile.to_kdl().is_ok());
    }

    #[test]
    fn profile_name_rejects_path_traversal() {
        assert!(validate_profile_name("").is_err());
        assert!(validate_profile_name("../evil").is_err());
        assert!(validate_profile_name("a/b").is_err());
        assert!(validate_profile_name(".hidden").is_err());
        assert!(validate_profile_name("archive_1.0-fast").is_ok());
    }

    #[test]
    fn save_list_and_delete_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let profile = QualityProfile::default_named("custom");
        let saved = profile.save(dir.path()).unwrap();
        assert!(saved.is_file());
        assert_eq!(
            QualityProfile::list_profile_names(dir.path()).unwrap(),
            vec!["custom".to_string()]
        );
        let loaded = QualityProfile::load(&saved).unwrap();
        assert_eq!(loaded, profile);
        QualityProfile::delete_profile(dir.path(), "custom").unwrap();
        assert!(
            QualityProfile::list_profile_names(dir.path())
                .unwrap()
                .is_empty()
        );
    }
}
