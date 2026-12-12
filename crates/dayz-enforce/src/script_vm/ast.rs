//! Complete Enforce Script Abstract Syntax Tree (`ast`).

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub is_modded: bool,
    pub is_override: bool,
    pub is_static: bool,
    pub is_const: bool,
    pub is_private: bool,
    pub is_protected: bool,
    pub is_ref: bool,
    pub is_autoptr: bool,
    pub is_proto: bool,
    pub is_native: bool,
    pub is_external: bool,
    pub is_out: bool,
    pub is_inout: bool,
    pub is_owned: bool,
    pub is_sealed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRef {
    pub name: String,
    pub type_args: Vec<TypeRef>,
    pub is_array: bool,
}

impl TypeRef {
    pub fn simple(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            type_args: Vec::new(),
            is_array: false,
        }
    }

    pub fn void() -> Self {
        Self::simple("void")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProgramUnit {
    pub origin: String,
    pub items: Vec<TopLevelItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TopLevelItem {
    Enum(EnumDecl),
    Typedef(TypedefDecl),
    Class(ClassDecl),
    Function(FunctionDecl),
    GlobalVar(VarDeclStmt),
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDecl {
    pub is_modded: bool,
    pub name: String,
    pub base: Option<String>,
    pub variants: Vec<EnumVariant>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumVariant {
    pub name: String,
    pub value: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedefDecl {
    pub alias: String,
    pub target: TypeRef,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassDecl {
    pub modifiers: Modifiers,
    pub name: String,
    pub type_params: Vec<String>,
    pub base: Option<TypeRef>,
    pub members: Vec<ClassMember>,
    pub is_forward: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClassMember {
    Field(VarDeclStmt),
    Method(FunctionDecl),
    Enum(EnumDecl),
    Typedef(TypedefDecl),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Normal,
    Constructor,
    Destructor,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FunctionDecl {
    pub modifiers: Modifiers,
    pub kind: MethodKind,
    pub return_type: TypeRef,
    pub name: String,
    pub params: Vec<ParamDecl>,
    pub body: Option<Vec<Stmt>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParamDecl {
    pub modifiers: Modifiers,
    pub ty: TypeRef,
    pub name: String,
    pub default_value: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VarDeclarator {
    pub name: String,
    pub is_array: bool,
    pub array_size: Option<Expr>,
    pub init: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VarDeclStmt {
    pub modifiers: Modifiers,
    pub ty: TypeRef,
    pub declarators: Vec<VarDeclarator>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ForEachVar {
    pub ty: Option<TypeRef>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SwitchLabel {
    Case(Expr),
    Default,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchCase {
    pub labels: Vec<SwitchLabel>,
    pub stmts: Vec<Stmt>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Block(Vec<Stmt>),
    Empty,
    VarDecl(VarDeclStmt),
    If {
        cond: Expr,
        then_branch: Box<Stmt>,
        else_branch: Option<Box<Stmt>>,
    },
    While {
        cond: Expr,
        body: Box<Stmt>,
    },
    DoWhile {
        body: Box<Stmt>,
        cond: Expr,
    },
    For {
        init: Option<Box<Stmt>>,
        cond: Option<Expr>,
        step: Vec<Expr>,
        body: Box<Stmt>,
    },
    ForEach {
        key_var: Option<ForEachVar>,
        val_var: ForEachVar,
        iterable: Expr,
        body: Box<Stmt>,
    },
    Switch {
        expr: Expr,
        cases: Vec<SwitchCase>,
    },
    Break,
    Continue,
    Return(Option<Expr>),
    Delete(Expr),
    ExprStmt(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    ModAssign,
    BitAndAssign,
    BitOrAssign,
    BitXorAssign,
    ShlAssign,
    ShrAssign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    LogicalAnd,
    LogicalOr,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Pos,
    Not,
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOp {
    Inc,
    Dec,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    VecLit([f32; 3]),
    This,
    Super,
    Ident(String),
    ArrayLit(Vec<Expr>),
    Unary {
        op: UnOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Assign {
        op: AssignOp,
        target: Box<Expr>,
        value: Box<Expr>,
    },
    Ternary {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
    },
    Member {
        object: Box<Expr>,
        member: String,
    },
    Scoped {
        base: Box<Expr>,
        member: String,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    New {
        ty: TypeRef,
        args: Vec<Expr>,
    },
    Delete(Box<Expr>),
    PrefixUpdate {
        op: UpdateOp,
        target: Box<Expr>,
    },
    PostfixUpdate {
        op: UpdateOp,
        target: Box<Expr>,
    },
    Cast {
        ty: TypeRef,
        expr: Box<Expr>,
    },
}

/// Parses a DayZ vector string literal `"x y z"` (three whitespace-separated finite floats).
pub fn parse_vector_literal(s: &str) -> Option<[f32; 3]> {
    let mut parts = s.split_whitespace();
    let x: f32 = parts.next()?.parse().ok()?;
    let y: f32 = parts.next()?.parse().ok()?;
    let z: f32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Some([x, y, z])
    } else {
        None
    }
}
