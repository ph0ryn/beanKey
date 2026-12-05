//! Compiled-in model sources, digests, and destination layout.

/// A single model file downloaded straight to its destination directory.
#[derive(Debug, Clone, Copy)]
pub struct FileSpec<'a> {
    pub url: &'a str,
    pub directory: &'a str,
    pub file_name: &'a str,
    pub sha256: &'a str,
}

/// One fixed file extracted from a model archive.
#[derive(Debug, Clone, Copy)]
pub struct ArchiveFile<'a> {
    pub name: &'a str,
    pub sha256: &'a str,
}

/// A model directory populated from a ZIP archive.
#[derive(Debug, Clone, Copy)]
pub struct ArchiveSpec<'a> {
    pub url: &'a str,
    pub directory: &'a str,
    /// Directory prefix inside the archive that is stripped on extraction.
    pub prefix: &'a str,
    pub files: &'a [ArchiveFile<'a>],
}

/// Description of one installable model target.
#[derive(Debug, Clone, Copy)]
pub enum InstallSpec<'a> {
    File(FileSpec<'a>),
    Archive(ArchiveSpec<'a>),
}

impl InstallSpec<'_> {
    /// Destination directory name, also used as the command-line target name.
    pub fn name(&self) -> &str {
        match self {
            Self::File(spec) => spec.directory,
            Self::Archive(spec) => spec.directory,
        }
    }
}

/// The fixed models beanKey can install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Zenzai,
    LmTypo,
}

impl Target {
    pub const ALL: &'static [Self] = &[Self::Zenzai, Self::LmTypo];

    pub fn name(self) -> &'static str {
        match self {
            Self::Zenzai => ZENZAI.directory,
            Self::LmTypo => LM_TYPO.directory,
        }
    }

    /// Compiled-in source and layout for this target.
    pub fn install_spec(self) -> InstallSpec<'static> {
        match self {
            Self::Zenzai => InstallSpec::File(ZENZAI),
            Self::LmTypo => InstallSpec::Archive(LM_TYPO),
        }
    }
}

pub const ZENZAI: FileSpec<'static> = FileSpec {
    url: "https://huggingface.co/Miwa-Keita/zenz-v3.2-small-gguf/resolve/c67e03e07d215c869f591b274c1631170d3e11fe/ggml-model-Q5_K_M.gguf",
    directory: "zenzai",
    file_name: "model.gguf",
    sha256: "29c223d4c23327b80fd13ebb5ab2555057a46317997d5da391584ffbef0db673",
};

pub const LM_TYPO: ArchiveSpec<'static> = ArchiveSpec {
    url: "https://huggingface.co/Miwa-Keita/input_n5_lm_v1/resolve/6153c4693ee202049b6cb834396e658562c147b3/input_n5_lm_v1.zip",
    directory: "lm-typo",
    prefix: "input_n5_lm_v1/",
    files: &[
        ArchiveFile {
            name: "lm_c_abc.marisa",
            sha256: "bac5cebd4734ae173e77da512c9c5fbd3bd3ff6d7c3d1506aeb79517635d51c4",
        },
        ArchiveFile {
            name: "lm_c_bc.marisa",
            sha256: "319044e1edadbd58e11d4ac41d30a79114958cfaa2cb23816adc6c39c8cbfb71",
        },
        ArchiveFile {
            name: "lm_r_xbx.marisa",
            sha256: "3fdc44aab8309f0f073b53ccee166f896b97e7c1fdc30f500b005a25b6d107c3",
        },
        ArchiveFile {
            name: "lm_u_abx.marisa",
            sha256: "963b9dcee29351ab4b1940258d7f1aadd1b630991f1c0b6e794944933607989a",
        },
        ArchiveFile {
            name: "lm_u_xbc.marisa",
            sha256: "00022728f1a951a117039c070d0f6b7c34e240ce95660193a77f9077b7338ad3",
        },
    ],
};
