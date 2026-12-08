use std::collections::BTreeSet;

use super::UVar;
use crate::{FormatModule, Label};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum UScope<'a> {
    #[default]
    Empty,
    Multi(&'a UMultiScope<'a>),
    Single(USingleScope<'a>),
}

impl<'a> UScope<'a> {
    pub const fn new() -> Self {
        Self::Empty
    }

    pub(crate) fn get_uvar_by_name(&self, name: &str) -> Option<UVar> {
        match self {
            UScope::Empty => None,
            UScope::Multi(multi) => multi.get_uvar_by_name(name),
            UScope::Single(single) => single.get_uvar_by_name(name),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct UMultiScope<'a> {
    pub(crate) parent: &'a UScope<'a>,
    pub(crate) entries: Vec<(Label, UVar)>,
}

impl<'a> UMultiScope<'a> {
    pub fn new(parent: &'a UScope<'a>) -> Self {
        Self {
            parent,
            entries: Vec::new(),
        }
    }

    pub fn with_capacity(parent: &'a UScope<'a>, capacity: usize) -> Self {
        Self {
            parent,
            entries: Vec::with_capacity(capacity),
        }
    }

    pub fn push(&mut self, name: Label, v: UVar) {
        self.entries.push((name, v));
    }

    pub(crate) fn get_uvar_by_name(&self, name: &str) -> Option<UVar> {
        for (n, v) in self.entries.iter().rev() {
            if n == name {
                return Some(*v);
            }
        }
        self.parent.get_uvar_by_name(name)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct USingleScope<'a> {
    pub(crate) parent: &'a UScope<'a>,
    pub(crate) name: &'a str,
    pub(crate) uvar: UVar,
}

impl<'a> USingleScope<'a> {
    pub const fn new(parent: &'a UScope<'a>, name: &'a str, uvar: UVar) -> USingleScope<'a> {
        Self { parent, name, uvar }
    }

    pub(crate) fn get_uvar_by_name(&self, name: &str) -> Option<UVar> {
        if self.name == name {
            return Some(self.uvar);
        }
        self.parent.get_uvar_by_name(name)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum ViewScope<'a> {
    #[default]
    Empty,
    Single(ViewSingleScope<'a>),
    Multi(&'a ViewMultiScope<'a>),
}

impl<'a> ViewScope<'a> {
    pub const fn new() -> Self {
        Self::Empty
    }

    pub(crate) fn includes_name(&self, name: &str) -> bool {
        match self {
            ViewScope::Empty => false,
            ViewScope::Single(s) => s.includes_name(name),
            ViewScope::Multi(m) => m.includes_name(name),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ViewMultiScope<'a> {
    pub(crate) parent: &'a ViewScope<'a>,
    pub(crate) entries: BTreeSet<Label>,
}

impl<'a> ViewMultiScope<'a> {
    pub fn new(parent: &'a ViewScope<'a>) -> Self {
        Self {
            parent,
            entries: BTreeSet::new(),
        }
    }

    /// Records the presence of a view-kinded dep-format parameter in this scope.
    ///
    /// # Panics
    ///
    /// Will panic if the same identifier is added twice to the same local scope (but not if it is
    /// re-used across layers of scope).
    pub fn push_view(&mut self, name: Label) {
        // NOTE - we can technically avoid this clone, but not without reducing performance or having to over-engineer a bespoke solution
        let _name = name.clone();
        if !self.entries.insert(name) {
            unreachable!("duplicate parameter identifier in format view-params: {_name}");
        }
    }

    pub(crate) fn includes_name(&self, name: &str) -> bool {
        self.entries.contains(name) || self.parent.includes_name(name)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ViewSingleScope<'a> {
    pub(crate) parent: &'a ViewScope<'a>,
    pub(crate) name: &'a str,
}

impl<'a> ViewSingleScope<'a> {
    pub const fn new(parent: &'a ViewScope<'a>, name: &'a str) -> ViewSingleScope<'a> {
        Self { parent, name }
    }

    pub(crate) fn includes_name(&self, name: &str) -> bool {
        self.name == name || self.parent.includes_name(name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DynScope<'a> {
    Empty,
    Single(DynSingleScope<'a>),
}

impl<'a> DynScope<'a> {
    pub const fn new() -> Self {
        Self::Empty
    }

    pub(crate) fn get_dynf_var_by_name(&self, label: &str) -> Option<UVar> {
        match self {
            DynScope::Empty => None,
            DynScope::Single(single) => single.get_dynf_var_by_name(label),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DynSingleScope<'a> {
    pub(crate) parent: &'a DynScope<'a>,
    pub(crate) name: &'a str,
    pub(crate) dynf_var: UVar,
}

impl<'a> DynSingleScope<'a> {
    pub const fn new(parent: &'a DynScope<'a>, name: &'a str, dynf_var: UVar) -> Self {
        Self {
            parent,
            name,
            dynf_var,
        }
    }

    pub(crate) fn get_dynf_var_by_name(&self, label: &str) -> Option<UVar> {
        if label == self.name {
            Some(self.dynf_var)
        } else {
            self.parent.get_dynf_var_by_name(label)
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Ctxt<'a> {
    pub(crate) module: &'a FormatModule,
    pub(crate) scope: &'a UScope<'a>,
    pub(crate) dyn_s: DynScope<'a>,
    pub(crate) views: ViewScope<'a>,
}

impl<'a> Ctxt<'a> {
    pub const fn new(module: &'a FormatModule, scope: &'a UScope<'a>) -> Self {
        Self {
            module,
            scope,
            dyn_s: DynScope::new(),
            views: ViewScope::new(),
        }
    }
    /// Returns a copy of `self` with the given `UScope` instead of `self.scope`.
    pub(crate) fn with_scope(&'a self, scope: &'a UScope<'a>) -> Ctxt<'a> {
        Self {
            module: self.module,
            dyn_s: self.dyn_s,
            views: self.views,
            scope,
        }
    }

    pub(crate) fn with_view_binding(&'a self, name: &'a str) -> Ctxt<'a> {
        Self {
            module: self.module,
            dyn_s: self.dyn_s,
            scope: self.scope,
            views: ViewScope::Single(ViewSingleScope::new(&self.views, name)),
        }
    }

    pub(crate) fn with_view_bindings(&'a self, views: &'a ViewMultiScope<'a>) -> Ctxt<'a> {
        Self {
            module: self.module,
            dyn_s: self.dyn_s,
            views: ViewScope::Multi(views),
            scope: self.scope,
        }
    }

    pub(crate) fn with_dyn_binding(&'a self, name: &'a str, dynf_var: UVar) -> Ctxt<'a> {
        Self {
            module: self.module,
            dyn_s: DynScope::Single(DynSingleScope::new(&self.dyn_s, name, dynf_var)),
            scope: self.scope,
            views: self.views.clone(),
        }
    }
}

mod __impls {
    use super::*;

    impl<'a> From<&'a FormatModule> for Ctxt<'a> {
        fn from(value: &'a FormatModule) -> Self {
            let scope = &UScope::Empty;
            Self::new(value, scope)
        }
    }
}
