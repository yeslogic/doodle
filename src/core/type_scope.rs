use crate::{Label, ValueType, typecheck};

#[derive(Debug, Clone)]
pub enum ValueKind<T> {
    /// A local 'view' of an input buffer (e.g. `ReadScope`).
    View,
    Value(T),
    Format(T),
}

pub struct TypeScope<'a, T = ValueType> {
    parent: Option<&'a TypeScope<'a, T>>,
    names: Vec<Label>,
    types: Vec<ValueKind<T>>,
    /// The types each [`ValueType::Rec`] refers to, indexed by level (a `FormatModule`'s
    /// registered format types); shared by every child of the root scope.
    rec_types: &'a [ValueType],
}

impl<'a, T> TypeScope<'a, T> {
    pub(crate) fn new() -> Self {
        Self::with_rec_types(&[])
    }

    /// Constructs a root scope that resolves [`ValueType::Rec`] against `rec_types`.
    pub(crate) fn with_rec_types(rec_types: &'a [ValueType]) -> Self {
        let parent = None;
        let names = Vec::new();
        let types = Vec::new();
        TypeScope {
            parent,
            names,
            types,
            rec_types,
        }
    }

    pub(crate) fn child(parent: &'a TypeScope<'a, T>) -> Self {
        let rec_types = parent.rec_types;
        let parent = Some(parent);
        let names = Vec::new();
        let types = Vec::new();
        TypeScope {
            parent,
            names,
            types,
            rec_types,
        }
    }

    /// Replaces a head [`ValueType::Rec`] in `t` with the type it refers to, so that `t` can be
    /// destructured. Applied wherever a component type is extracted from a larger one (variable
    /// lookup, projections, pattern destructuring), which is the only way a `Rec` can reach the
    /// head of a type: a registered format type itself always has a structural head.
    pub(crate) fn unfold(&self, t: ValueType) -> ValueType {
        match t {
            ValueType::Rec(level) if level < self.rec_types.len() => self.rec_types[level].clone(),
            other => other,
        }
    }

    /// Unifies `a` and `b`, resolving any [`ValueType::Rec`] they contain.
    pub(crate) fn unify(
        &self,
        a: &ValueType,
        b: &ValueType,
    ) -> Result<ValueType, typecheck::error::UnificationError<ValueType>> {
        a.unify_with(b, self.rec_types)
    }

    pub(crate) fn push(&mut self, name: Label, t: T) {
        self.names.push(name);
        self.types.push(ValueKind::Value(t));
    }

    pub(crate) fn push_format(&mut self, name: Label, t: T) {
        self.names.push(name);
        self.types.push(ValueKind::Format(t));
    }

    pub(crate) fn push_view(&mut self, name: Label) {
        self.names.push(name);
        self.types.push(ValueKind::View);
    }

    pub(crate) fn get_type_by_name(&self, name: &str) -> &ValueKind<T> {
        for (i, n) in self.names.iter().enumerate().rev() {
            if n == name {
                return &self.types[i];
            }
        }
        if let Some(scope) = self.parent {
            scope.get_type_by_name(name)
        } else {
            panic!("variable not found: {name}");
        }
    }
}
