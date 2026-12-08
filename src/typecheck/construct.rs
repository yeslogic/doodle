use super::*;

// SECTION - Construction and instantiation in the meta-context
impl TypeChecker {
    /// Constructs a typechecker with initially 0 meta-variables.
    pub fn new() -> Self {
        Self {
            constraints: Vec::new(),
            aliases: Vec::new(),
            varmaps: VarMapMap::new(),
            level_vars: HashMap::new(),
            void_table: OnceCell::new(),
            nominal_cycles_only: true,
            pending_recs: Vec::new(),
            pending_cast_defaults: Vec::new(),
            // sub_extension: EmbeddedResolver::new(),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    /// Returns the number of individual `UVar`s in the meta-context of `self`.
    ///
    /// May panic in debug builds if, for any reason, the internal state has diverged
    /// (i.e. different numbers of aliases and constraints).
    pub fn size(&self) -> usize {
        if cfg!(debug_assertions) {
            self.check_uvar_sanity();
        }
        self.constraints.len()
    }

    /// Instantiates a new [`VarMap`] object in the typechecker meta-context and returns an identifier pointing to it.
    pub(super) fn init_varmap(&mut self) -> VMId {
        self.varmaps.get_new_id()
    }

    /// Instantiates a new UVar and immediately equates it with a specified UType
    ///
    /// Useful primarily for preserving traversal-order requirements for down-the-line association with
    /// otherwise untyped Format-tree nodes
    ///
    /// This should never return `Err(_)` unless something catastrophic has happened, or it was called
    /// with an improper `UType` (e.g. one that references an out-of-range UVar at the time it was constructed)
    pub(super) fn init_var_simple(&mut self, typ: UType) -> TCResult<(UVar, Rc<UType>)> {
        let newvar = self.get_new_uvar();
        let rc = Rc::new(typ);
        let constr = Constraint::Equiv(rc.clone());
        self.unify_var_constraint(newvar, constr)?;
        Ok((newvar, rc))
    }

    /// Instantiates a new UVar with no known constraints or aliases, returning it by-value
    pub(super) fn get_new_uvar(&mut self) -> UVar {
        let ret = UVar(self.constraints.len());
        self.constraints.push(Constraints::new());
        self.aliases.push(Alias::new());
        ret
    }

    /// Same as [`get_new_uvar`](Self::get_new_uvar), but additionally informs the initial constraints to indicate that the type
    /// must be numeric
    pub(super) fn get_new_uvar_numtree(&mut self) -> UVar {
        let var = self.get_new_uvar();
        let constr = Constraint::NumTree(IntSet::ZAny);
        self.unify_var_constraint(var, constr).unwrap();
        var
    }
}
// !SECTION
