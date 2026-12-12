//! Clean-room synthetic integration tests for the full Enforce Script VM:
//! preprocessor, AST/parser, OOP inheritance & modded class chains, generics,
//! `foreach`/`switch`, `Param1`..`Param4`, `CastTo`, `string`/`Math`/`vector`,
//! full custom `init.c` + Workshop mod runtime (`RPCManager`, `CallQueue`, `GetGame`),
//! and strict sandbox limits.

use dayz_enforce::{
    CompiledScriptProgram, EnforceVmRuntime, ModParamValue, ModScriptSource, ScriptCompileError,
    VmExecContext, VmExecError,
    mission_server::WorldDate,
    script_vm::{PreprocessorConfig, VirtualIncludeMap},
};
use std::collections::HashMap;

#[test]
fn preprocessor_defines_conditionals_includes_comments_and_limits() {
    let mut includes = HashMap::new();
    includes.insert(
        "MyMod/scripts/4_World/constants.c".to_string(),
        r#"
#pragma once
#define BONUS_HP 25
#define ADD_SCALED(a, b) \
    (((a) + (b)) * 3)
#define MAKE_TAG(prefix, num) prefix##_##num
#define STR(x) #x
int g_HeaderIncluded = 1;
"#
        .to_string(),
    );
    includes.insert(
        "MyMod/scripts/4_World/nested.c".to_string(),
        r#"
#include "MyMod\scripts\4_World\constants.c"
// Second include of pragma-once header is cleanly skipped:
#include "MyMod/scripts/4_World/constants.c"
int GetBonus() { return BONUS_HP; }
"#
        .to_string(),
    );

    let init_src = r#"
#include "MyMod/scripts/4_World/nested.c"
#define FEATURE_LEVEL 2

// Inactive branch include to non-existent file must NOT fail:
#ifdef CLIENT_ONLY_UNDEFINED
#include "does/not/exist.c"
#endif

#if defined(SERVER) && defined(DAYZ_1_30) && (FEATURE_LEVEL >= 2) && !defined(DISABLED_MOD)
int RunPreprocTest() {
    string url = "https://example.invalid/a//b/*not_comment*/";
    int MAKE_TAG(val, 1) = ADD_SCALED(4, 6) + GetBonus(); // (4+6)*3 + 25 = 55
    string label = STR(CustomLabel);
    Print(url);
    Print(label);
    return val_1;
}
#elif FEATURE_LEVEL == 1
int RunPreprocTest() { return -1; }
#else
int RunPreprocTest() { return -2; }
#endif

#undef FEATURE_LEVEL
int WasUndefed() {
#ifndef FEATURE_LEVEL
    return 1;
#else
    return 0;
#endif
}
"#;

    let mut defines = HashMap::new();
    defines.insert("CUSTOM_FLAG".to_string(), "1".to_string());

    let program =
        CompiledScriptProgram::compile_bundle_with_defines(&[], init_src, &includes, &defines)
            .expect("compile with includes & defines");
    let mut vm = EnforceVmRuntime::default();
    let mut ctx = VmExecContext::default();

    let (res, _) = vm
        .call_global(&program, "RunPreprocTest", &[], &mut ctx)
        .expect("run preproc test");
    assert_eq!(res, ModParamValue::Int(55));
    assert_eq!(
        ctx.print_log,
        vec!["https://example.invalid/a//b/*not_comment*/", "CustomLabel"]
    );

    let (undef_res, _) = vm
        .call_global(&program, "WasUndefed", &[], &mut ctx)
        .expect("run WasUndefed");
    assert_eq!(undef_res, ModParamValue::Int(1));

    // Include cycle detection
    let mut cycle_inc = HashMap::new();
    cycle_inc.insert("a.c".to_string(), "#include \"b.c\"\n".to_string());
    cycle_inc.insert("b.c".to_string(), "#include \"a.c\"\n".to_string());
    let cyc_err = CompiledScriptProgram::compile_bundle_with_includes(
        &[],
        "#include \"a.c\"\nvoid main() {}",
        &cycle_inc,
    )
    .unwrap_err();
    assert!(matches!(cyc_err, ScriptCompileError::Preprocess { .. }));

    // Include depth limit
    let mut deep_inc = VirtualIncludeMap::new();
    for i in 0..8 {
        deep_inc.insert(format!("h{i}.c"), format!("#include \"h{}.c\"\n", i + 1));
    }
    deep_inc.insert("h8.c", "int leaf = 1;\n");
    let cfg = PreprocessorConfig {
        max_include_depth: 4,
        ..PreprocessorConfig::default()
    };
    let depth_err = CompiledScriptProgram::compile_bundle_with_config(
        &[],
        "#include \"h0.c\"\nvoid main() {}",
        &cfg,
        Some(&deep_inc),
    )
    .unwrap_err();
    assert!(matches!(depth_err, ScriptCompileError::Preprocess { .. }));

    // Macro bomb limit
    let bomb_src = r#"
#define M0 1 1
#define M1 M0 M0
#define M2 M1 M1
#define M3 M2 M2
#define M4 M3 M3
#define M5 M4 M4
#define M6 M5 M5
#define M7 M6 M6
#define M8 M7 M7
#define M9 M8 M8
int x = M9;
"#;
    let bomb_cfg = PreprocessorConfig {
        max_macro_expansions: 64,
        ..PreprocessorConfig::default()
    };
    let bomb_err =
        CompiledScriptProgram::compile_bundle_with_config(&[], bomb_src, &bomb_cfg, None)
            .unwrap_err();
    assert!(matches!(bomb_err, ScriptCompileError::Preprocess { .. }));
}

#[test]
fn enums_typedefs_and_proto_declarations() {
    let src = r#"
enum LootFlags {
    NONE = 0,
    MILITARY = 0x01,
    MEDICAL = 0x02,
    INDUSTRIAL = 1 << 2,
    COMBINED = MILITARY | MEDICAL,
    AUTO_NEXT,
    ERR_CODE = -5
};

modded enum LootFlags {
    MODDED_EXTRA
};

typedef array<string> TStringArray;
typedef TStringArray TNameList;
typedef map<string, int> TScoreMap;
typedef Param2<string, int> TEntryPair;

proto native int ExternalUnimplementedNative(int x);
external void ExternalHookStub(string msg);

int TestEnumsAndTypedefs() {
    int a = LootFlags.MILITARY + LootFlags.AUTO_NEXT + ERR_CODE + MODDED_EXTRA;
    // MILITARY(1) + AUTO_NEXT(4) + ERR_CODE(-5) + MODDED_EXTRA(-4) = -4
    ref TNameList names = new TNameList;
    names.Insert("alpha");
    names.Insert("beta");

    ref TScoreMap scores = new TScoreMap();
    scores.Insert("alpha", 10);
    scores.Set("beta", 20);

    ref TEntryPair pair = new TEntryPair("gamma", 30);

    int stubVal = ExternalUnimplementedNative(99);
    ExternalHookStub("noop");

    return a + names.Count() + scores.Get("alpha") + scores.Get("beta") + pair.param2 + stubVal;
    // -4 + 2 + 10 + 20 + 30 + 0 = 58
}
"#;
    let program = CompiledScriptProgram::compile_mission_init(src).expect("compile");
    assert_eq!(program.enum_value(Some("LootFlags"), "COMBINED"), Some(3));
    assert_eq!(program.enum_value(Some("LootFlags"), "AUTO_NEXT"), Some(4));
    assert_eq!(program.enum_value(None, "ERR_CODE"), Some(-5));
    assert_eq!(program.enum_value(Some("LootFlags"), "MODDED_EXTRA"), Some(-4));

    let mut vm = EnforceVmRuntime::default();
    let mut ctx = VmExecContext::default();
    let (res, _) = vm
        .call_global(&program, "TestEnumsAndTypedefs", &[], &mut ctx)
        .expect("run");
    assert_eq!(res, ModParamValue::Int(58));
}

#[test]
fn oop_inheritance_modded_chains_ctors_dtors_statics_and_out_params() {
    let mod_a = ModScriptSource::new(
        "@ModA",
        r#"
class VehicleUnit {
    static int s_AliveCount = 0;
    protected int m_BasePower = 10;
    string m_Label;

    void VehicleUnit(string label = "generic") {
        m_Label = label;
        s_AliveCount++;
    }

    void ~VehicleUnit() {
        Print("dtor:VehicleUnit:" + m_Label);
        s_AliveCount--;
    }

    int ComputeScore() {
        return m_BasePower;
    }

    int GetBaseOnly() {
        return 7;
    }
}

class ArmoredUnit : VehicleUnit {
    int m_Armor = 5;

    void ArmoredUnit(string label = "armored", int armor = 20) {
        m_Label = label;
        m_Armor = armor;
    }

    void ~ArmoredUnit() {
        Print("dtor:ArmoredUnit:" + m_Label);
    }

    override int ComputeScore() {
        return super.ComputeScore() + m_Armor + super.GetBaseOnly();
    }
}
"#,
    );

    let mod_b = ModScriptSource::new(
        "@ModB",
        r#"
modded class VehicleUnit {
    override int ComputeScore() {
        return super.ComputeScore() + 100;
    }
}

modded class ArmoredUnit {
    override int ComputeScore() {
        return super.ComputeScore() + 1000;
    }
}
"#,
    );

    let init_src = r#"
void SwapInts(inout int a, inout int b) {
    int tmp = a;
    a = b;
    b = tmp;
}

void SquareAndCube(int n, out int sq, out int cube) {
    sq = n * n;
    cube = n * n * n;
}

int RunOopSuite() {
    ref ArmoredUnit u = new ArmoredUnit("BTR");
    // ComputeScore chain: VehicleUnit(10) -> modded VehicleUnit(+100) -> ArmoredUnit(+20 + GetBaseOnly(7)) -> modded ArmoredUnit(+1000) = 1137
    int score = u.ComputeScore();
    int aliveBefore = VehicleUnit.s_AliveCount; // 1

    delete u;
    int aliveAfter = VehicleUnit.s_AliveCount; // 0
    bool nulled = (u == null);

    int x = 3, y = 9;
    SwapInts(x, y);
    int sq = 0, cube = 0;
    SquareAndCube(4, sq, cube);

    ref array<int> pair = new array<int>;
    pair.Insert(11);
    pair.Insert(22);
    SwapInts(pair[0], pair[1]);

    if (!nulled || aliveBefore != 1 || aliveAfter != 0) {
        return -1;
    }
    return score + x * 10 + y + sq + cube + pair[0];
    // 1137 + 90 + 3 + 16 + 64 + 22 = 1332
}
"#;

    let program =
        CompiledScriptProgram::compile_bundle(&[mod_a, mod_b], init_src).expect("compile OOP");
    let mut vm = EnforceVmRuntime::default();
    let mut ctx = VmExecContext::default();

    let (res, _) = vm
        .call_global(&program, "RunOopSuite", &[], &mut ctx)
        .expect("run OOP suite");
    assert_eq!(res, ModParamValue::Int(1332));
    assert_eq!(
        ctx.print_log,
        vec!["dtor:ArmoredUnit:BTR", "dtor:VehicleUnit:BTR"]
    );
}

#[test]
fn control_flow_foreach_switch_fallthrough_and_all_operators() {
    let src = r#"
int g_SideEffects = 0;
bool BumpAndTrue() {
    g_SideEffects++;
    return true;
}

int RunControlAndOps() {
    // Short-circuit && and ||
    bool sc1 = false && BumpAndTrue();
    bool sc2 = true || BumpAndTrue();
    if (sc1 || !sc2 || g_SideEffects != 0) return -100;

    // do-while
    int dw = 0;
    do { dw += 2; } while (dw < 6); // 6

    // for with continue/break + switch with stacked cases & fallthrough
    int swTotal = 0;
    for (int i = 0; i < 6; i++) {
        switch (i) {
            case 0:
            case 1:
                swTotal += 1;
                break;
            case 2:
                swTotal += 10; // intentional fallthrough into case 3!
            case 3:
                swTotal += 100;
                break;
            case 4:
                continue; // continues outer for-loop!
            default:
                swTotal += 1000;
                break;
        }
        swTotal += 1; // skipped on i == 4 because of continue
    }
    // i=0: +1+1=2; i=1: +1+1=2; i=2: +10+100+1=111; i=3: +100+1=101; i=4: continue (0); i=5: +1000+1=1001
    // swTotal = 2 + 2 + 111 + 101 + 1001 = 1217

    // foreach on array (1-var and 2-var), map (2-var), set (1-var)
    ref array<int> nums = { 5, 10, 15 };
    int arrSum = 0;
    foreach (int v : nums) arrSum += v; // 30
    int idxSum = 0;
    foreach (int idx, int val : nums) idxSum += idx * val; // 0*5 + 1*10 + 2*15 = 40

    ref map<string, int> m = new map<string, int>;
    m.Insert("a", 2);
    m.Insert("b", 3);
    int mapSum = 0;
    foreach (string k, int mv : m) {
        if (k == "b") mapSum += mv * 10; else mapSum += mv;
    } // 32

    // Bitwise, shifts, compound assigns, prefix/postfix ++/--, ternary, casts
    int bits = 1;
    bits <<= 4;   // 16
    bits |= 0x05; // 21
    bits ^= 0x01; // 20
    bits &= 0x1E; // 20
    bits >>= 1;   // 10
    bits %= 7;    // 3
    int p1 = bits++; // p1 = 3, bits = 4
    int p2 = ++bits; // p2 = 5, bits = 5
    int p3 = bits--; // p3 = 5, bits = 4
    int p4 = --bits; // p4 = 3, bits = 3
    int tern = (p2 > p1) ? (int)3.9 : 99; // 3

    return dw + swTotal + arrSum + idxSum + mapSum + p1 + p2 + p3 + p4 + tern;
    // 6 + 1217 + 30 + 40 + 32 + 3 + 5 + 5 + 3 + 3 = 1344
}
"#;
    let program = CompiledScriptProgram::compile_mission_init(src).expect("compile");
    let mut vm = EnforceVmRuntime::default();
    let mut ctx = VmExecContext::default();
    let (res, _) = vm
        .call_global(&program, "RunControlAndOps", &[], &mut ctx)
        .expect("run");
    assert_eq!(res, ModParamValue::Int(1344));
}

#[test]
fn containers_array_map_set_full_api() {
    let src = r#"
int RunContainers() {
    // array<T>
    ref array<string> a = new array<string>;
    a.Insert("charlie");
    a.Insert("alpha");
    a.InsertAt("bravo", 1); // ["charlie", "bravo", "alpha"]
    a.Sort();               // ["alpha", "bravo", "charlie"]
    if (a.Get(0) != "alpha" || a.Find("bravo") != 1 || !a.Contains("charlie")) return -1;
    a.Invert();             // ["charlie", "bravo", "alpha"]
    a.Set(1, "delta");      // ["charlie", "delta", "alpha"]
    a.RemoveItem("delta");  // ["charlie", "alpha"]
    a.Insert("echo");       // ["charlie", "alpha", "echo"]
    a.RemoveOrdered(0);     // ["alpha", "echo"]
    if (a.Get(0) != "alpha" || a.Get(1) != "echo") return -2;

    ref array<string> b = new array<string>;
    b.Copy(a);
    b.Resize(4);
    if (b.Count() != 4) return -3;
    int ridx = a.GetRandomIndex();
    string rel = a.GetRandomElement();
    if (ridx < 0 || ridx >= a.Count() || rel.Length() == 0) return -4;
    a.Remove(0);
    if (a.Count() != 1) return -5;
    a.Clear();
    if (a.Count() != 0) return -6;

    // map<K, V>
    ref map<string, int> m = new map<string, int>;
    bool ins1 = m.Insert("x", 10);
    bool insDup = m.Insert("x", 99);
    m.Set("x", 15);
    m["y"] = 25;
    if (!ins1 || insDup || m.Get("x") != 15 || m["y"] != 25 || !m.Contains("y") || m.Count() != 2) return -7;
    if (m.GetKey(0) != "x" || m.GetElement(1) != 25) return -8;
    ref array<string> keys = m.GetKeyArray();
    ref array<int> vals = m.GetValueArray();
    if (keys.Count() != 2 || vals.Count() != 2) return -9;
    m.Remove("x");
    if (m.Contains("x") || m.Count() != 1) return -10;
    m.Clear();
    if (m.Count() != 0) return -11;

    // set<T>
    ref set<int> s = new set<int>;
    int s0 = s.Insert(100);
    int sDup = s.Insert(100);
    int s1 = s.Insert(200);
    int s2 = s.Insert(300);
    if (s0 != 0 || sDup != -1 || s1 != 1 || s2 != 2 || s.Count() != 3) return -12;
    if (s.Find(200) != 1 || s.Get(2) != 300) return -13;
    s.RemoveItem(200);
    if (s.Count() != 2 || s.Find(200) != -1) return -14;
    s.Remove(0);
    if (s.Get(0) != 300) return -15;
    s.Clear();
    if (s.Count() != 0) return -16;

    return 42;
}
"#;
    let program = CompiledScriptProgram::compile_mission_init(src).expect("compile");
    let mut vm = EnforceVmRuntime::default();
    let mut ctx = VmExecContext::default();
    let (res, _) = vm
        .call_global(&program, "RunContainers", &[], &mut ctx)
        .expect("run");
    assert_eq!(res, ModParamValue::Int(42));
}

#[test]
fn params_and_cast_to_runtime_hierarchy() {
    let src = r#"
class Animal {
    string Speak() { return "..."; }
}
class Dog : Animal {
    override string Speak() { return "woof"; }
}
class Cat : Animal {
    override string Speak() { return "meow"; }
}

int RunParamsAndCast() {
    // Param1..Param4
    ref Param1<int> p1 = new Param1<int>(7);
    ref Param2<string, int> p2 = new Param2<string, int>("ammo", 30);
    ref Param3<int, float, bool> p3 = new Param3<int, float, bool>(1, 2.5, true);
    ref Param4<string, int, int, int> p4 = new Param4<string, int, int, int>("pos", 10, 20, 30);
    p2.param2 = 45;
    if (p1.param1 != 7 || p2.param1 != "ammo" || p2.param2 != 45 || !p3.param3 || p4.param4 != 30) return -1;

    // Class.CastTo hierarchy verification
    ref Animal a = new Dog();
    Dog d;
    Cat c;
    bool okDog = Class.CastTo(d, a);
    bool okCat = Class.CastTo(c, a);
    if (!okDog || d == null || d.Speak() != "woof") return -2;
    if (okCat || c != null) return -3;

    // Direct CastTo + null source
    Animal a2;
    bool okUp = CastTo(a2, d);
    Dog dNull;
    bool okNull = Class.CastTo(dNull, null);
    if (!okUp || okNull || dNull != null) return -4;

    // Param base -> Param2 downcast passes, Param3 fails
    Param rawP = p2;
    Param2<string, int> p2Cast;
    Param3<int, int, int> p3Cast;
    if (!Class.CastTo(p2Cast, rawP) || p2Cast.param2 != 45) return -5;
    if (Class.CastTo(p3Cast, rawP) || p3Cast != null) return -6;

    // typename / Type() / IsInherited / Spawn
    typename dt = d.Type();
    if (dt.ToString() != "Dog" || !dt.IsInherited(Animal) || dt.IsInherited(Cat)) return -7;
    Animal spawned;
    if (!Class.CastTo(spawned, dt.Spawn()) || spawned.Speak() != "woof") return -8;

    return 100;
}
"#;
    let program = CompiledScriptProgram::compile_mission_init(src).expect("compile");
    let mut vm = EnforceVmRuntime::default();
    let mut ctx = VmExecContext::default();
    let (res, _) = vm
        .call_global(&program, "RunParamsAndCast", &[], &mut ctx)
        .expect("run");
    assert_eq!(res, ModParamValue::Int(100));
}

#[test]
fn stdlib_string_math_vector_and_print_format() {
    let src = r#"
int RunStdlib() {
    // string methods
    string s = "  Hello, DayZ, World  ";
    string trimmed = s.Trim();
    if (trimmed.Length() != 18) return -1;
    if (!trimmed.Contains("DayZ")) return -2;
    if (trimmed.IndexOf("DayZ") != 7) return -3;
    if (trimmed.IndexOfFrom(8, ",") != 11) return -4;
    if (trimmed.Substring(7, 4) != "DayZ") return -5;
    if (trimmed.Get(0) != "H") return -6;

    string low = trimmed.ToLower();
    string up = trimmed.ToUpper();
    if (low.Substring(0, 5) != "hello" || up.Substring(0, 5) != "HELLO") return -7;
    string rep = trimmed.Replace("World", "Chernarus");
    if (!rep.Contains("Chernarus")) return -8;

    ref array<string> parts = new array<string>;
    trimmed.Split(", ", parts);
    if (parts.Count() != 3 || parts[1] != "DayZ") return -9;
    if ("42".ToInt() != 42 || Math.AbsFloat("3.25".ToFloat() - 3.25) > 0.001) return -10;

    // Math methods & constants
    if (Math.AbsInt(-12) != 12) return -11;
    if (Math.Min(3, 9) != 3 || Math.Max(3, 9) != 9) return -12;
    if (Math.Clamp(15, 0, 10) != 10) return -13;
    if (Math.Floor(3.9) != 3.0 || Math.Ceil(3.1) != 4.0 || Math.Round(3.6) != 4.0) return -14;
    if (Math.AbsFloat(Math.Sqrt(81.0) - 9.0) > 0.001) return -15;
    if (Math.AbsFloat(Math.Pow(2.0, 5.0) - 32.0) > 0.001) return -16;
    if (Math.AbsFloat(Math.Sin(Math.PI * 0.5) - 1.0) > 0.001) return -17;
    if (Math.AbsFloat(Math.Cos(0.0) - 1.0) > 0.001) return -18;
    if (Math.AbsFloat(Math.Tan(0.0)) > 0.001) return -19;
    if (Math.AbsFloat(Math.Atan2(1.0, 1.0) * Math.RAD2DEG - 45.0) > 0.01) return -20;
    int ri = Math.RandomIntInclusive(5, 7);
    if (ri < 5 || ri > 7) return -21;

    // vector literals, Vector(), methods & arithmetic
    vector a = Vector(0, 0, 0);
    vector b = "3 4 0";
    vector c = '0 0 12';
    if (Math.AbsFloat(vector.Distance(a, b) - 5.0) > 0.001) return -22;
    if (Math.AbsFloat(vector.DistanceSq(a, b) - 25.0) > 0.001) return -23;
    if (Math.AbsFloat((b + c).Length() - 13.0) > 0.001) return -24;
    vector bn = b.Normalized();
    if (Math.AbsFloat(bn[0] - 0.6) > 0.001 || Math.AbsFloat(bn[1] - 0.8) > 0.001) return -25;
    if (Math.AbsFloat(vector.Dot(b, Vector(1, 2, 0)) - 11.0) > 0.001) return -26;
    b[2] = 5.0;
    if (b.ToString() != "3 4 5") return -27;

    PrintFormat("Player %1 scored %2 at %3", "Survivor", 99, b.ToString());
    return 1;
}
"#;
    let program = CompiledScriptProgram::compile_mission_init(src).expect("compile");
    let mut vm = EnforceVmRuntime::default();
    let mut ctx = VmExecContext::default();
    let (res, _) = vm
        .call_global(&program, "RunStdlib", &[], &mut ctx)
        .expect("run");
    assert_eq!(res, ModParamValue::Int(1));
    assert_eq!(ctx.print_log, vec!["Player Survivor scored 99 at 3 4 5"]);
}

#[test]
fn full_custom_init_c_and_workshop_mod_lifecycle() {
    let workshop_mod = ModScriptSource::new(
        "@TraderCore",
        r#"
modded class PlayerBase {
    int m_Currency = 500;
    void AddCurrency(int amount) {
        m_Currency += amount;
    }
    int GetCurrency() {
        return m_Currency;
    }
}

modded class MissionServer {
    int m_TraderTicks = 0;

    override void OnInit() {
        super.OnInit();
        GetRPCManager().AddRPC("TraderCore", "BuyItem", this, SingleplayerExecutionType.Server);
        GetGame().GetCallQueue(CALL_CATEGORY_SYSTEM).CallLater(this.OnTraderHeartbeat, 1000, true);
        Print("TraderCore:OnInit");
    }

    void OnTraderHeartbeat() {
        m_TraderTicks++;
        PrintFormat("Heartbeat #%1 at %2ms", m_TraderTicks, GetGame().GetTime());
    }

    void BuyItem(CallType type, ParamsReadContext ctx, PlayerIdentity sender, Object target) {
        Param2<string, int> req;
        if (!ctx.Read(req)) return;
        string item = req.param1;
        int qty = req.param2;
        PrintFormat("RPC BuyItem sender=%1 item=%2 qty=%3", sender.GetPlainId(), item, qty);
        GetRPCManager().SendRPC("TraderCore", "BuyReceipt", new Param2<string, int>(item, qty), true, sender);
    }
}
"#,
    );

    let custom_init = r#"
void main() {
    Hive hive = GetHive();
    if (hive) hive.InitOnline();
    GetCEApi().AvoidPlayer("7500 0 7500", 50.0);
    GetGame().GetWorld().SetDate(2026, 10, 15, 8, 30);
}

class CustomDeathmatchMission : MissionServer {
    int m_EventCount = 0;
    int m_UpdateCount = 0;
    Object m_Crate;

    void CustomDeathmatchMission() {
        Print("CustomDeathmatchMission:ctor");
    }

    override void OnInit() {
        super.OnInit();
        m_Crate = GetGame().CreateObjectEx("WoodenCrate", "7500 10 7500", ECE_PLACE_ON_SURFACE);
        Print("CustomDeathmatchMission:OnInit");
    }

    override PlayerBase CreateCharacter(PlayerIdentity identity, vector pos, ParamsReadContext ctx, string characterName) {
        EntityAI ent = GetGame().CreatePlayer(identity, characterName, pos, 0, "NONE");
        PlayerBase player;
        Class.CastTo(player, ent);
        GetGame().SelectPlayer(identity, player);
        return player;
    }

    override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
        player.RemoveAllItems();
        player.SetPosition("7510 12 7520");
        player.SetOrientation("90 0 0");
        player.SetHealth("", "", 85.0);
        EntityAI jacket = player.GetInventory().CreateAttachment("TrackSuitJacket_Blue");
        EntityAI bandage = player.GetInventory().CreateInInventory("BandageDressing");
        player.SetQuickBarEntityShortcut(bandage, 1);
        player.AddCurrency(250);
        player.MessageStatus("Welcome " + player.GetIdentity().GetName());
        player.MessageAction("Currency=" + player.GetCurrency());
        if (player.FindAttachmentBySlotName("TrackSuitJacket_Blue") != null) {
            PrintFormat("Equipped %1 hp=%2", player.GetIdentity().GetPlainId(), player.GetHealth("", ""));
        }
    }

    override void OnClientReady(PlayerIdentity identity, PlayerBase player) {
        super.OnClientReady(identity, player);
        ref array<Man> online = new array<Man>;
        GetGame().GetPlayers(online);
        PrintFormat("Ready uid=%1 online=%2", identity.GetId(), online.Count());
    }

    override void OnUpdate(float timeslice) {
        m_UpdateCount++;
    }

    override void OnEvent(EventType eventTypeId, Param params) {
        m_EventCount++;
        Param2<string, int> info;
        if (Class.CastTo(info, params)) {
            PrintFormat("Event %1 tag=%2 code=%3", eventTypeId, info.param1, info.param2);
        }
    }

    override void OnClientDisconnected(PlayerIdentity identity, PlayerBase player, string uid, int logoutTime) {
        super.OnClientDisconnected(identity, player, uid, logoutTime);
        if (m_Crate != null) {
            GetGame().ObjectDelete(m_Crate);
            m_Crate = null;
        }
        Print("Disconnected:" + uid);
    }
}

Mission CreateCustomMission(string path) {
    Print("CreateCustomMission:" + path);
    return new CustomDeathmatchMission();
}
"#;

    let program =
        CompiledScriptProgram::compile_bundle(&[workshop_mod], custom_init).expect("compile");
    let mut vm = EnforceVmRuntime::default();
    let mut ctx = VmExecContext::default();

    // 1. main()
    vm.run_main(&program, &mut ctx).expect("main");
    assert!(ctx.hive_initialized);
    assert!(ctx.hive_online);
    assert_eq!(ctx.world_date, WorldDate::new(2026, 10, 15, 8, 30));
    assert!(!ctx.ce_api_calls.is_empty());

    // 2. CreateCustomMission + OnInit
    vm.run_create_custom_mission(&program, "mpmissions\\custom.chernarusplus", &mut ctx)
        .expect("CreateCustomMission");
    let init_out = vm.run_mission_hook(&program, "OnInit", &mut ctx).expect("OnInit");
    assert_eq!(init_out.executed_layers, 2);
    assert_eq!(
        vm.registered_rpcs(),
        vec![("TraderCore".to_string(), "BuyItem".to_string())]
    );
    assert_eq!(vm.pending_call_queue_len(), 1);
    assert!(
        ctx.spawned_objects
            .iter()
            .any(|(n, _)| n == "WoodenCrate")
    );

    // 3. CreateCharacter -> StartingEquipSetup -> OnClientReady
    vm.run_create_character(
        &program,
        "76561198000000042",
        "Alice",
        [7500.0, 10.0, 7500.0],
        "SurvivorF_Eva",
        &mut ctx,
    )
    .expect("CreateCharacter");
    assert_eq!(
        ctx.selected_player_uid.as_deref(),
        Some("76561198000000042")
    );

    vm.run_mission_hook(&program, "StartingEquipSetup", &mut ctx)
        .expect("StartingEquipSetup");
    assert_eq!(ctx.player_position, [7510.0, 12.0, 7520.0]);
    assert_eq!(ctx.player_orientation, [90.0, 0.0, 0.0]);
    assert!((ctx.player_health01 - 0.85).abs() < 1e-4);
    assert_eq!(ctx.starting_inventory, vec!["BandageDressing"]);
    assert_eq!(
        ctx.quickbar_shortcuts,
        vec![("BandageDressing".to_string(), 1)]
    );
    assert_eq!(
        ctx.player_messages,
        vec![
            ("status".to_string(), "Welcome Alice".to_string()),
            ("action".to_string(), "Currency=750".to_string()),
        ]
    );

    vm.run_mission_hook(&program, "OnClientReady", &mut ctx)
        .expect("OnClientReady");
    assert!(
        ctx.print_log
            .iter()
            .any(|l| l == "Ready uid=76561198000000042 online=1")
    );

    // 4. OnUpdate + OnEvent
    vm.run_on_update(&program, 0.05, &mut ctx).expect("OnUpdate");
    vm.run_on_event(
        &program,
        5,
        &[ModParamValue::Str("chat".to_string()), ModParamValue::Int(7)],
        &mut ctx,
    )
    .expect("OnEvent");
    assert!(
        ctx.print_log
            .iter()
            .any(|l| l == "Event 5 tag=chat code=7")
    );

    // 5. Runtime @CF RPC dispatch -> invokes TraderCore::BuyItem and emits receipt RPC
    ctx.emitted_cf_rpcs.clear();
    let rpc_out = vm
        .dispatch_script_rpc(
            &program,
            "TraderCore",
            "BuyItem",
            "76561198000000042",
            &[
                ModParamValue::Str("Canteen".to_string()),
                ModParamValue::Int(2),
            ],
            &mut ctx,
        )
        .expect("dispatch_script_rpc");
    assert_eq!(rpc_out.executed_layers, 1);
    assert!(
        ctx.print_log
            .iter()
            .any(|l| l == "RPC BuyItem sender=76561198000000042 item=Canteen qty=2")
    );
    assert_eq!(ctx.emitted_cf_rpcs.len(), 1);
    assert_eq!(ctx.emitted_cf_rpcs[0].mod_name, "TraderCore");
    assert_eq!(ctx.emitted_cf_rpcs[0].func_name, "BuyReceipt");
    assert_eq!(
        ctx.emitted_cf_rpcs[0].params,
        vec![
            ModParamValue::Str("Canteen".to_string()),
            ModParamValue::Int(2),
        ]
    );

    // 6. CallQueue ticks (repeating 1000ms timer)
    vm.tick_call_queue(&program, 500, &mut ctx).expect("tick 500ms");
    assert!(!ctx.print_log.iter().any(|l| l.starts_with("Heartbeat #")));
    vm.tick_call_queue(&program, 600, &mut ctx).expect("tick 1100ms");
    assert!(ctx.print_log.iter().any(|l| l == "Heartbeat #1 at 1100ms"));
    vm.tick_call_queue(&program, 1000, &mut ctx).expect("tick 2100ms");
    assert!(ctx.print_log.iter().any(|l| l == "Heartbeat #2 at 2100ms"));

    // 7. OnClientDisconnected -> ObjectDelete(m_Crate)
    vm.run_mission_hook(&program, "OnClientDisconnected", &mut ctx)
        .expect("OnClientDisconnected");
    assert_eq!(ctx.deleted_objects, vec!["WoodenCrate"]);
    assert!(
        ctx.print_log
            .iter()
            .any(|l| l == "Disconnected:76561198000000042")
    );
}

#[test]
fn sandbox_bounds_and_malformed_scripts_never_panic() {
    // 1. Call depth exceeded on infinite recursion
    let rec_src = r#"
int Recurse(int n) {
    return Recurse(n + 1);
}
"#;
    let rec_prog = CompiledScriptProgram::compile_mission_init(rec_src).expect("compile rec");
    let mut vm = EnforceVmRuntime::new(100_000);
    vm.set_max_call_depth(16);
    let mut ctx = VmExecContext::default();
    let rec_err = vm
        .call_global(&rec_prog, "Recurse", &[ModParamValue::Int(0)], &mut ctx)
        .unwrap_err();
    assert!(matches!(
        rec_err,
        VmExecError::CallDepthExceeded { max_depth: 16, .. }
    ));

    // 2. Heap object limit enforced cleanly on retained allocations
    let heap_src = r#"
class Node { int v; }
void LeakHeap() {
    ref array<ref Node> keep = new array<ref Node>;
    for (int i = 0; i < 100; i++) {
        keep.Insert(new Node());
    }
}
"#;
    let heap_prog = CompiledScriptProgram::compile_mission_init(heap_src).expect("compile heap");
    let mut heap_vm = EnforceVmRuntime::new(50_000);
    heap_vm.set_max_heap_objects(16);
    let heap_err = heap_vm
        .call_global(&heap_prog, "LeakHeap", &[], &mut ctx)
        .unwrap_err();
    assert!(matches!(
        heap_err,
        VmExecError::HeapLimitExceeded { max_objects: 16, .. }
    ));

    // 2b. Non-retained temporary allocations are reclaimed by GC cleanly under a tight heap cap
    let gc_src = r#"
class TempBox { int n; void TempBox(int x) { n = x; } }
int AllocTemporaries() {
    int sum = 0;
    for (int i = 0; i < 60; i++) {
        ref TempBox t = new TempBox(i);
        sum += t.n;
    }
    return sum;
}
"#;
    let gc_prog = CompiledScriptProgram::compile_mission_init(gc_src).expect("compile gc");
    let mut gc_vm = EnforceVmRuntime::new(50_000);
    gc_vm.set_max_heap_objects(16);
    let (gc_sum, _) = gc_vm
        .call_global(&gc_prog, "AllocTemporaries", &[], &mut ctx)
        .expect("non-retained temporaries must be reclaimed by GC");
    assert_eq!(gc_sum, ModParamValue::Int(1770));

    // 3. String doubling bomb + div-by-zero + null deref + OOB indexing never panic
    let safe_src = r#"
int SafeEdgeCases() {
    string s = "abcdefgh";
    for (int i = 0; i < 25; i++) {
        s = s + s;
    }
    int a = 10 / 0;
    int b = 10 % 0;
    float c = 1.0 / 0.0;
    string empty = s[-5];
    ref array<int> arr = new array<int>;
    int oob = arr[99];
    Object nilObj = null;
    delete nilObj;
    if (a == 0 && b == 0 && c == 0.0 && empty == "" && oob == 0 && s.Length() <= 1048576) {
        return 1;
    }
    return 0;
}
"#;
    let safe_prog = CompiledScriptProgram::compile_mission_init(safe_src).expect("compile safe");
    let mut safe_vm = EnforceVmRuntime::new(10_000);
    let (res, _) = safe_vm
        .call_global(&safe_prog, "SafeEdgeCases", &[], &mut ctx)
        .expect("safe edge cases");
    assert_eq!(res, ModParamValue::Int(1));

    // 4. Cyclic inheritance & malformed scripts return Err cleanly without panicking
    let malformed_samples = [
        "class A : B {} class B : A {}",
        "class Unclosed { void Foo( {",
        "void main() { int x = \"unterminated;",
        "void main() { /* unterminated comment",
        "#ifdef SERVER\nvoid main() {}",
        "#else\nvoid main() {}",
        "void main() { switch (1) { bad_token; } }",
        "void main() { int x = (((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))); }",
    ];
    for sample in malformed_samples {
        assert!(
            CompiledScriptProgram::compile_mission_init(sample).is_err(),
            "malformed sample should return Err cleanly: {sample}"
        );
    }
}

#[test]
fn adversarial_utf8_macro_bomb_cyclic_typedef_and_depth_bypasses_fail_safely() {
    // 1. Multibyte UTF-8 after `\x`, ASCII punctuation, or inside `#if` must never panic
    let utf8_string_ok = r#"
string GetUtf8HexFallback() {
    string s = "\x€";
    return s;
}
"#;
    let utf8_prog =
        CompiledScriptProgram::compile_mission_init(utf8_string_ok).expect("valid utf8 string");
    let mut vm = EnforceVmRuntime::default();
    let mut ctx = VmExecContext::default();
    let (v, _) = vm
        .call_global(&utf8_prog, "GetUtf8HexFallback", &[], &mut ctx)
        .expect("run utf8 string");
    assert_eq!(v, ModParamValue::Str("x€".to_string()));

    for bad_utf8 in [
        "void main() { int x = 1 + é; }",
        "void main() { int x = <€; }",
        "void main() { int x = <<€; }",
        "#if 1 + é\nvoid main() {}\n#endif",
    ] {
        assert!(
            CompiledScriptProgram::compile_mission_init(bad_utf8).is_err(),
            "malformed UTF-8 script must return Err without panic: {bad_utf8}"
        );
    }

    // 2. Billion-laughs function-like macro bomb hits OutputSizeLimitExceeded cleanly in 3 expansions
    let mut body = String::new();
    for _ in 0..200 {
        body.push_str("x ");
    }
    let laughs = format!("#define B(x) {body}\nint v = B(B(B(1)));\n");
    let laughs_cfg = PreprocessorConfig {
        max_output_bytes: 16 * 1024,
        ..PreprocessorConfig::default()
    };
    let laughs_err =
        CompiledScriptProgram::compile_bundle_with_config(&[], &laughs, &laughs_cfg, None)
            .unwrap_err();
    assert!(matches!(laughs_err, ScriptCompileError::Preprocess { .. }));

    // 3. Cyclic generic typedefs (self-referential and mutually recursive) fail cleanly without stack overflow
    for cyclic_td in [
        "typedef array<A> A; A x;",
        "typedef array<B> A; typedef array<A> B; A x;",
        "typedef A A; A x;",
        "typedef map<string, array<B>> A; typedef array<A> B; void f() { A m; }",
    ] {
        let err = CompiledScriptProgram::compile_mission_init(cyclic_td).unwrap_err();
        assert!(
            matches!(err, ScriptCompileError::Parse { .. }),
            "cyclic typedef must return Parse Err: {cyclic_td}"
        );
    }

    // 4. Parser and `#if` unary/assign/ternary right-recursive depth bypasses return Err without stack overflow
    let deep_if_unary = format!("#if {}1\nvoid main() {{}}\n#endif", "!".repeat(200));
    assert!(CompiledScriptProgram::compile_mission_init(&deep_if_unary).is_err());

    let deep_assign = format!("void main() {{ int a; {}1; }}", "a=".repeat(200));
    assert!(CompiledScriptProgram::compile_mission_init(&deep_assign).is_err());

    let deep_ternary = format!(
        "void main() {{ int x = {}0; }}",
        "1?1:".repeat(200)
    );
    assert!(CompiledScriptProgram::compile_mission_init(&deep_ternary).is_err());
}

#[test]
fn gc_roots_live_temporaries_and_cleans_up_frames_after_default_arg_error() {
    // 5. Temporary live arguments & receiver & array literals must survive mid-expression GC!
    let temp_src = r#"
class Box {
    int v;
    void Box(int x) { v = x; }
    int AddTwo(Box a, Box b) { return v + a.v + b.v; }
}

int SumThree(Box a, Box b, Box c) {
    return a.v + b.v + c.v;
}

int TestTempRooting() {
    // Burn a few dead temporaries first so heap fills right during the 3-arg call below
    for (int i = 0; i < 6; i++) {
        new Box(999);
    }
    // Under max_heap_objects = 8, evaluating the 3rd arg triggers GC while args 1 & 2 are live temporaries!
    int s1 = SumThree(new Box(10), new Box(20), new Box(30));
    // MethodCall receiver + args under GC pressure
    int s2 = (new Box(100)).AddTwo(new Box(200), new Box(300));
    // ArrayLit elements under GC pressure
    ref array<ref Box> arr = { new Box(1), new Box(2), new Box(3) };
    int s3 = arr[0].v + arr[1].v + arr[2].v;
    return s1 + s2 + s3; // 60 + 600 + 6 = 666
}
"#;
    let temp_prog = CompiledScriptProgram::compile_mission_init(temp_src).expect("compile temp");
    let mut vm = EnforceVmRuntime::new(50_000);
    vm.set_max_heap_objects(8);
    let mut ctx = VmExecContext::default();
    let (res, _) = vm
        .call_global(&temp_prog, "TestTempRooting", &[], &mut ctx)
        .expect("live temporary args/receiver/array elements must survive GC");
    assert_eq!(res, ModParamValue::Int(666));

    // 6. Default-argument fuel error must unwind frame_local_roots & active_roots cleanly for subsequent calls
    let def_err_src = r#"
class Hold { int x; void Hold(int v) { x = v; } }

int SpinForever() {
    while (1) {}
    return 1;
}

int WithBadDefault(int a = SpinForever()) {
    return a;
}

int WithBadDefaultOut(out int o, int a = SpinForever()) {
    o = a;
    return a;
}

int AfterErrorAllocCheck() {
    int sum = 0;
    for (int i = 0; i < 40; i++) {
        ref Hold h = new Hold(i);
        sum += h.x;
    }
    return sum;
}

int TriggerOutDefault() {
    int dst = 0;
    return WithBadDefaultOut(dst);
}
"#;
    let def_prog = CompiledScriptProgram::compile_mission_init(def_err_src).expect("compile def");
    let mut err_vm = EnforceVmRuntime::new(100);
    err_vm.set_max_heap_objects(8);

    // Trigger default-arg FuelExhausted in BOTH normal and out-param call paths
    let err1 = err_vm
        .call_global(&def_prog, "WithBadDefault", &[], &mut ctx)
        .unwrap_err();
    assert!(matches!(err1, VmExecError::FuelExhausted { .. }));

    let err2 = err_vm
        .call_global(&def_prog, "TriggerOutDefault", &[], &mut ctx)
        .unwrap_err();
    assert!(matches!(err2, VmExecError::FuelExhausted { .. }));

    // Subsequent call on the same VM must work with intact GC frame roots and reclaim temporaries!
    err_vm.set_max_steps(50_000);
    let (sum, _) = err_vm
        .call_global(&def_prog, "AfterErrorAllocCheck", &[], &mut ctx)
        .expect("VM frame roots must stay clean after default-arg errors");
    assert_eq!(sum, ModParamValue::Int(780));
}

#[test]
fn dynamic_string_pool_reclaims_temporaries_and_enforces_limits() {
    // 1. Long-lived OnUpdate + CallLater creating temporary formatted/concatenated strings across 250 ticks
    //    must reclaim unreachable strings while preserving persistent mission & global strings.
    let tick_src = r#"
string g_KeepTag = "keep_" + "global";

class StringTickMission : MissionServer {
    string persistent_note;
    int tick_count = 0;

    override void OnInit() {
        persistent_note = "persisted_" + "mission_state";
        GetGame().GetCallQueue(CALL_CATEGORY_SYSTEM).CallLater(OnPulse, 50, true);
    }

    void OnPulse() {
        string pulse = "pulse_" + tick_count.ToString() + "_tag";
        int n = pulse.Length();
        if (n < 0) {
            Print(pulse);
        }
    }

    override void OnUpdate(float timeslice) {
        tick_count += 1;
        string tmp = "frame_" + tick_count.ToString() + "_" + timeslice.ToString();
        string formatted = string.Format("tick=%1 len=%2", tick_count, tmp.Length());
        if (formatted.Length() < 0) {
            Print(formatted);
        }
    }

    string ReadPersistent() {
        return persistent_note + "|" + g_KeepTag + "|" + tick_count.ToString();
    }
}

Mission CreateCustomMission(string path) {
    return new StringTickMission();
}

string CheckMissionState() {
    StringTickMission m;
    if (Class.CastTo(m, GetGame().GetMission())) {
        return m.ReadPersistent();
    }
    return "";
}
"#;
    let check_prog = CompiledScriptProgram::compile_mission_init(tick_src).expect("compile tick_src");
    let mut vm = EnforceVmRuntime::new(50_000);
    let mut ctx = VmExecContext::default();
    vm.run_create_custom_mission(&check_prog, "mpmissions\\dayzOffline.chernarusplus", &mut ctx)
        .expect("CreateCustomMission");
    vm.run_mission_hook(&check_prog, "OnInit", &mut ctx)
        .expect("OnInit");

    for _ in 0..250 {
        vm.tick_call_queue(&check_prog, 50, &mut ctx)
            .expect("tick_call_queue");
        vm.run_on_update(&check_prog, 0.05, &mut ctx)
            .expect("OnUpdate");
    }

    // Persistent strings stay intact while temporary strings stay bounded under post-hook GC threshold (64).
    assert!(
        vm.live_dyn_strs() <= 64,
        "expected <= 64 live dyn strings after 250 ticks, got {}",
        vm.live_dyn_strs()
    );
    assert!(
        vm.dyn_str_pool_len() <= 64,
        "expected compact dyn_str pool <= 64 after GC, got {}",
        vm.dyn_str_pool_len()
    );
    let (state, _) = vm
        .call_global(&check_prog, "CheckMissionState", &[], &mut ctx)
        .expect("CheckMissionState");
    assert_eq!(
        state,
        ModParamValue::Str("persisted_mission_state|keep_global|250".to_string())
    );

    // Under an even tighter 16-string budget, 200 ticks still reclaim temporaries without failing.
    let mut tight_vm = EnforceVmRuntime::new(50_000);
    tight_vm.set_max_dyn_strs(16);
    tight_vm
        .run_create_custom_mission(&check_prog, "mpmissions\\dayzOffline.chernarusplus", &mut ctx)
        .expect("CreateCustomMission tight");
    tight_vm
        .run_mission_hook(&check_prog, "OnInit", &mut ctx)
        .expect("OnInit tight");
    for _ in 0..200 {
        tight_vm
            .tick_call_queue(&check_prog, 50, &mut ctx)
            .expect("tick tight");
        tight_vm
            .run_on_update(&check_prog, 0.05, &mut ctx)
            .expect("update tight");
    }
    assert!(tight_vm.live_dyn_strs() <= 16);
    assert!(tight_vm.dyn_str_pool_len() <= 16);
    let (tight_state, _) = tight_vm
        .call_global(&check_prog, "CheckMissionState", &[], &mut ctx)
        .expect("CheckMissionState tight");
    assert_eq!(
        tight_state,
        ModParamValue::Str("persisted_mission_state|keep_global|200".to_string())
    );

    // 2. Multi-allocation String::Split, Map::GetKeyArray, and foreach over Map under tight DynStr limit
    let multi_src = r#"
int TestMultiDynStrRooting() {
    ref map<string, int> m = new map<string, int>();
    for (int i = 0; i < 40; i++) {
        m.Insert("key_" + i.ToString(), i);
    }
    ref array<string> keys = m.GetKeyArray();
    int total = keys.Count();
    foreach (string k, int v : m) {
        if (k.Length() > 0) {
            total += v;
        }
    }
    string joined = "a,b,c,d,e,f,g,h,i,j";
    ref array<string> parts = joined.Split(",");
    total += parts.Count();
    return total;
}
"#;
    let multi_prog = CompiledScriptProgram::compile_mission_init(multi_src).expect("compile multi");
    let mut multi_vm = EnforceVmRuntime::new(200_000);
    multi_vm.set_max_dyn_strs(128);
    let (multi_res, _) = multi_vm
        .call_global(&multi_prog, "TestMultiDynStrRooting", &[], &mut ctx)
        .expect("multi-alloc dyn strings must survive GC");
    // 40 keys + sum(0..40=780) + 10 parts = 830
    assert_eq!(multi_res, ModParamValue::Int(830));

    // 3. Unbounded live string retention fails cleanly with HeapLimitExceeded (both count & byte ceilings)
    let retain_src = r#"
void RetainStrings(int count) {
    ref array<string> keep = new array<string>();
    for (int i = 0; i < count; i++) {
        keep.Insert("retained_payload_" + i.ToString() + "_0123456789");
    }
}
"#;
    let retain_prog = CompiledScriptProgram::compile_mission_init(retain_src).expect("compile retain");
    let mut count_vm = EnforceVmRuntime::new(200_000);
    count_vm.set_max_dyn_strs(20);
    let count_err = count_vm
        .call_global(&retain_prog, "RetainStrings", &[ModParamValue::Int(40)], &mut ctx)
        .unwrap_err();
    assert!(matches!(
        count_err,
        VmExecError::HeapLimitExceeded { max_objects: 20, .. }
    ));

    let mut bytes_vm = EnforceVmRuntime::new(200_000);
    bytes_vm.set_max_dyn_str_bytes(256);
    let bytes_err = bytes_vm
        .call_global(&retain_prog, "RetainStrings", &[ModParamValue::Int(40)], &mut ctx)
        .unwrap_err();
    assert!(matches!(
        bytes_err,
        VmExecError::HeapLimitExceeded { max_objects: 256, .. }
    ));
}
