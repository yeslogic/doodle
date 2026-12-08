use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FormatCompiler {
    pub(super) params: CompilerParams,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct CompilerParams {
    pub alternate_processing_model: bool,
}

impl FormatCompiler {
    pub fn new(params: CompilerParams) -> Self {
        Self { params }
    }

    pub fn compile(&self, f: &FormatExt) -> Format {
        match f {
            FormatExt::Ground(gf) => Format::from(gf.clone()),
            FormatExt::Epi(ef) => self.compile_epi(ef),
            FormatExt::Meta(mf) => self.compile_meta(mf),
        }
    }

    pub fn compile_epi(&self, ef: &EpiFormat) -> Format {
        match ef {
            EpiFormat::Mono(mono_kind, fx) => {
                let f = Box::new(self.compile(fx));
                Format::from((mono_kind.clone(), f))
            }
            EpiFormat::Duo(duo_kind, fx0, fx1) => {
                let f0 = Box::new(self.compile(fx0));
                let f1 = Box::new(self.compile(fx1));
                Format::from((duo_kind.clone(), f0, f1))
            }
            EpiFormat::Poly(poly_kind, fxs) => {
                let fs = fxs.iter().map(|f| self.compile(f)).collect();
                Format::from((poly_kind.clone(), fs))
            }
            EpiFormat::Opt(opt_kind, opt_fx) => {
                let opt_f = opt_fx.as_ref().map(|f| Box::new(self.compile(f)));
                Format::from((opt_kind.clone(), opt_f))
            }
            EpiFormat::Pat(pat_kind, pat_fxs) => {
                let pat_fs = pat_fxs
                    .iter()
                    .map(|(p, f)| (p.clone(), self.compile(f)))
                    .collect();
                Format::from((pat_kind.clone(), pat_fs))
            }
        }
    }

    pub fn compile_meta(&self, mf: &MetaFormat) -> Format {
        match mf {
            MetaFormat::EngineSpecific {
                base_model,
                alt_model,
            } => {
                if self.params.alternate_processing_model {
                    self.compile(alt_model)
                } else {
                    self.compile(base_model)
                }
            }
        }
    }
}
