# qi 编译器 —— 构建 / 测试 / 发布入口
#
# 本地和 CI 走同一套目标，避免两边各写一份逐渐漂移。
# （之前 CI 的示例冒烟一直挂在「找不到 qi-runtime 归档」：workflow 把 runtime
#  克隆到 checkout 的兄弟目录，而编译器是在 checkout **内**找，差一级。
#  统一到这里之后，路径只有一处定义。）
#
# 常用：
#   make build            构建编译器（release）
#   make runtime          构建 qi-runtime 归档（独立 cargo 项目，容易漏）
#   make runtime-gui      构建 GUI 版 qi-runtime 归档（--features gui，独立 target 目录）
#   make test             库单测
#   make integration      tests/*.rs 集成测试（含标准库 奇语/FFI 对拍）
#   make typecheck        类型检查红码 + 绿码
#   make rc               引用计数回归
#   make run              `qi run` / `check-run` 的输入输出、退出码、清理
#   make pkg              `qi 包` 端到端（本机假注册中心，要 python3）
#   make stdlib           纯奇语标准库套件（要 qi-test 仓）
#   make regress          codegen 回归
#   make build-cache      构建缓存（命中/失配/QI_NO_CACHE/警告重放）
#   make ffi-link         FFI 链接控制（--库路径 / 直链 .a / macOS framework）
#   make bindgen          `qi 绑定` 端到端（zlib/libm/手写头文件 → 真链接真调用）
#   make examples         示例冒烟
#   make debuginfo        DWARF 调试信息验收（实跑 lldb 断点/单步/backtrace）
#   make fuzz             差分模糊（参考求值器 / 无优化 / 最大优化 三方比对）
#   make grpc             gRPC 全套互通验收（要 qi-grpc 仓）
#   make gui-smoke        GUI 冒烟（要显示环境 + GUI 版运行时，不进 ci；CI 里是单独的 job）
#   make gui-archive      运行时归档选择（CLI 程序链普通版、GUI 程序链 GUI 版，不开窗）
#   make ci               CI 跑的全部（= check naming test integration typecheck rc run pkg stdlib regress build-cache ffi-link bindgen examples debuginfo fuzz grpc wasm）
#   make install          装到 /usr/local（同步编译器 + 运行时归档）
#   make release V=2026.07.29-2   全量门禁 → 改版本号 → 提交 → 打 tag
#   make push-release V=…         推 tag（触发 Release workflow）

SHELL := /bin/bash
.DEFAULT_GOAL := help

# qi-runtime 现已合入本仓 ./qi-runtime（排除出根 Cargo workspace，保留独立 target/ 避免拖入 LLVM）。
RUNTIME_DIR ?= ./qi-runtime
RUNTIME_LIB := $(abspath $(RUNTIME_DIR)/target/release/libqi_runtime.a)
# wasm 版归档也跟着 RUNTIME_DIR 走：CI 里 qi-runtime 克隆在 qi 检出目录**旁边**，
# 编译器按自己所在仓库根去猜是猜不到的，必须像 QI_RUNTIME_LIB 一样显式传
WASM_RUNTIME_LIB := $(abspath $(RUNTIME_DIR)/wasm/target/wasm32-wasip1/release/libqi_runtime_wasm.a)
# GUI 版归档：同一份源码带 --features gui 编，放在**独立的** target 目录 ——
# 跟普通版共用 target/release 的话，两次构建会互相覆盖 libqi_runtime.a，
# 于是「服务器程序被迫链 ALSA」或「GUI 程序链到桩」取决于最后编的是哪个。
# 发布包里它改名叫 libqi_runtime_gui.a，编译器只在程序导入 标准库.图形化 时选它
# （qi/src/runtime_archive.rs）。Windows MSVC 下文件名是 qi_runtime.lib。
# --target-dir 用相对路径：Windows 上 make 的 abspath 给的是 /d/a/... 这种 MSYS
# 路径，cargo 不一定认；相对 qi/ 的路径两边都认（跟 make runtime 一个写法）。
RUNTIME_GUI_TARGET := $(RUNTIME_DIR)/target/gui
RUNTIME_GUI_LIB := $(abspath $(RUNTIME_GUI_TARGET)/release/libqi_runtime.a)

# target 目录问 cargo 要：本地 qi/ 是 qilang workspace 的成员，产物在
# 上一级的共享 target/；CI 里 qi 是独立 checkout，产物在 ./target/。
# 写死任何一个都会在另一边挂掉。
TARGET_DIR := $(shell cargo metadata --no-deps --format-version 1 2>/dev/null \
	| sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
QI := $(TARGET_DIR)/release/qi
PREFIX ?= /usr/local

# 构建缓存（src/build_cache.rs）默认写 ~/Library/Caches/qi / ~/.cache/qi。
# 测试套件一跑就编上千个一次性程序，别塞进用户自己的缓存（跑一遍 ci 能攒到
# 上限 2GB）—— 放到 target 里，cargo clean 一并清掉。显式设了就听外面的。
export QI_CACHE_DIR ?= $(TARGET_DIR)/qi-build-cache

# ── LLVM 版本：必须是 23 ────────────────────────────────────────
#
# llvm-sys 的 crate 名（llvm-sys 231）钉的是 LLVM 23.1。装了别的大版本时
# **它不会拒绝构建**，只会在生成 IR 时发出这一版的 intrinsic 签名，然后：
#
#   LLVM 模块校验失败: Intrinsic has incorrect return type! ptr @llvm.coro.end
#
# 于是 `make ci` 挂掉 17 条协程/调试信息断言，看起来像真 bug，实际上只是
# 本机装的大版本和 llvm-sys 不一致（当年是 21 vs 22）。这个错误信息里没有一个字提到版本。
#
# 更坑的是 homebrew：`llvm@21` 和 `llvm@22` 是**同一个 llvm formula 的别名**，
# 升级到 22 之后两个别名都被指向 22.1.8 —— `/opt/homebrew/opt/llvm@21`
# 这个名字直接在撒谎。所以下面按 Cellar 里的**真实版本目录**找，不认别名。
#
# mac 上还有一层：21.1.6 的 llvm-config 链的是 libz3.4.15.dylib，而 brew 的
# z3 早升到 4.16，于是 llvm-config 一跑就 dyld 报 Library not loaded。
# 补个软链就好（brew 升级 z3 之后可能要再补一次）：
#   ln -sfn /opt/homebrew/Cellar/z3/4.16.0/lib/libz3.dylib \
#           /opt/homebrew/opt/z3/lib/libz3.4.15.dylib
#
# 显式设了 LLVM_SYS_231_PREFIX 就用它（CI 就是这么干的），不去猜。
ifeq ($(origin LLVM_SYS_231_PREFIX), undefined)
  LLVM23 := $(firstword $(wildcard /opt/homebrew/Cellar/llvm/23.*) \
                        $(wildcard /opt/homebrew/Cellar/llvm@23/23.*) \
                        $(wildcard /usr/lib/llvm-23) \
                        $(wildcard /usr/local/opt/llvm@23))
  ifneq ($(LLVM23),)
    export LLVM_SYS_231_PREFIX := $(LLVM23)
  endif
endif

# 版本对不上就**当场停下**，别让它跑到 17 条看不懂的断言失败那儿去。
check-llvm:
	@if [ -n "$$LLVM_SYS_231_PREFIX" ]; then cfg="$$LLVM_SYS_231_PREFIX/bin/llvm-config"; \
	  else cfg=llvm-config; fi; \
	  v=$$("$$cfg" --version 2>/dev/null); \
	  case "$$v" in \
	    23.*) echo "LLVM $${v}  ($${LLVM_SYS_231_PREFIX:-PATH})" ;; \
	    "") echo "找不到 llvm-config。装 LLVM 23，或设 LLVM_SYS_231_PREFIX"; exit 1 ;; \
	    *) echo "LLVM 版本不对：找到 $${v}，要 23.x"; \
	       echo "  设 LLVM_SYS_231_PREFIX 指向 23，比如："; \
	       echo "    export LLVM_SYS_231_PREFIX=/opt/homebrew/Cellar/llvm/23.1.6"; \
	       echo "  （注意 /opt/homebrew/opt/llvm@NN 这类别名可能指向别的大版本，不可信）"; \
	       exit 1 ;; \
	  esac

.PHONY: help build runtime runtime-gui test test-runtime integration downstream typecheck rc run pkg stdlib regress build-cache ffi-link bindgen examples debuginfo fuzz grpc gui-smoke gui-archive check lint-strict ci install \
        release push-release clean version check-llvm

help:
	@awk '/^# 常用：/{f=1;next} /^$$/{f=0} f{sub(/^#[ ]?/,"");print}' $(MAKEFILE_LIST)

build:
	cargo build --release

# 单独一条目标，因为它最容易被忘：改了 runtime 不重建，链进去的还是旧归档，
# 不报错、只是行为对不上。
runtime:
	cargo build --release --manifest-path $(RUNTIME_DIR)/Cargo.toml

$(RUNTIME_LIB):
	$(MAKE) runtime

# Linux 上要 ALSA 开发包（alsa-sys 走 pkg-config）：apt install libasound2-dev pkg-config。
# X11 / Wayland / xkbcommon 是运行时 dlopen 的，编译期不需要。
runtime-gui:
	cargo build --release --features gui --manifest-path $(RUNTIME_DIR)/Cargo.toml \
	  --target-dir $(RUNTIME_GUI_TARGET)

$(RUNTIME_GUI_LIB):
	$(MAKE) runtime-gui

# --test-threads=1 不是图省事:标准库 FFI 有几个测试会改进程环境变量
# (os_ffi/env_ffi/system 的 set_var)，而**任何**并发读 env 的测试都可能撞上 ——
# macOS 上 setenv/getenv 并发就是直接 SIGSEGV，Rust 把 set_var 标成 unsafe
# 正是这个原因。只给写方上锁没用:读的地方遍布各处，找不全。
# 408 个测试串行 0.3 秒，代价可以忽略，换掉的是一整类偶发段错误
# (本地 make ci 撞到过一次，重跑三次又都过 —— 这种 flake 最费时间)。
test:
	cargo test --release --lib -- --test-threads=1

# 运行时不是 workspace 成员，上面那条测不到它。
test-runtime:
	cd qi-runtime && cargo test --release --lib

# tests/*.rs 全部集成测试。`make test` 只跑 --lib，这些以前没有任何门禁跑过。
# diff_fuzz 是 #[ignore]，仍归 make fuzz。
integration: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) cargo test --release --test '*'

# 红码（坏程序必须报错）与绿码（合法程序零误报）互为合同，必须一起跑。
typecheck: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/类型检查红码/断言.sh $(QI)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/类型检查绿码/断言.sh $(QI)

# 下游包（qi-web / qi-harness）用这份编译器还能不能过自己的测试。
# 自己的项目也能一起验：make downstream PROJECTS="/路径/甲 /路径/乙"
downstream: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/下游/断言.sh $(QI) $(PROJECTS)

rc: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/rc回归/断言.sh $(QI)

run: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/运行/断言.sh $(QI)

pkg: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/包管理/断言.sh $(QI)

# 纯奇语标准库套件要 `测试` 包（独立仓 qi-test）。QI_PACKAGES_PATH 按包名找目录，
# 而仓目录叫 qi-test，所以在 target 里放一个名为 测试 的软链。
# 本地没有 qi-test 就跳过；CI 设 QI_STDLIB_REQUIRE=1，缺了直接算失败。
QI_TEST_DIR ?= $(firstword $(wildcard $(CURDIR)/../packages/qi-test $(CURDIR)/../qi-test) $(CURDIR)/../qi-test)
QI_STDLIB_REQUIRE ?= 0
STDLIB_PACKAGES := $(TARGET_DIR)/stdlib-test-packages
stdlib: build $(RUNTIME_LIB)
	@if [ -f "$(QI_TEST_DIR)/qi.toml" ]; then \
	  mkdir -p "$(STDLIB_PACKAGES)" && ln -sfn "$(QI_TEST_DIR)" "$(STDLIB_PACKAGES)/测试" && \
	  QI_PACKAGES_PATH="$(STDLIB_PACKAGES)" QI_RUNTIME_LIB=$(RUNTIME_LIB) $(QI) test tests/stdlib; \
	elif [ "$(QI_STDLIB_REQUIRE)" = 1 ]; then \
	  echo "没有 $(QI_TEST_DIR)，标准库套件无法运行"; exit 1; \
	else \
	  echo "没有 $(QI_TEST_DIR)，跳过标准库套件"; \
	fi

regress: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/codegen回归/断言.sh $(QI)

# FFI 链接控制（--库路径 / 直链文件 / macOS framework）。**单列一条**是因为它
# 跟别的测试的失败方式不同：它要现场 cc + ar 造一个静态库，再让 qi 去链 ——
# 依赖的是机器上的 cc/ar 和链接器行为，不是编译器内部逻辑。混进 regress 里，
# 一旦某台机器没有 cc，看到的会是「codegen 回归挂了」这种指错方向的报错。
build-cache: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/构建缓存/断言.sh $(QI)

ffi-link: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/ffi链接/断言.sh $(QI)

# `qi 绑定` 的端到端验收（C 头文件 → 外部块 → 真链接真调用）。也**单列一条**：
# 它依赖机器上的 clang（要 -ast-dump=json）和系统头文件（zlib.h/math.h），
# 跟编译器内部逻辑无关，混进 regress 里失败信息会指错方向。
bindgen: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/绑定生成/断言.sh $(QI)

# 显式传 QI_RUNTIME_LIB：不依赖「归档正好在编译器找得到的相对位置」。
examples: build $(RUNTIME_LIB)
	QI_BIN=$(QI) QI_RUNTIME_LIB=$(RUNTIME_LIB) bash scripts/run_examples.sh

# gRPC 全套互通验收（qi-grpc 仓）。**gRPC 的故障方式是「挂着不动」和
# 「静默丢消息」，不是干脆的崩溃** —— 别的测试全绿也照样发现不了，
# 所以必须有一条专门盯它的。qi-grpc 不在时跳过（它是独立仓）。
# DWARF 调试信息验收。**必须实跑 lldb** —— 元数据「生成了」和调试器「用得上」
# 是两回事：模块标志漏一个、finalize 漏一次、macOS 的 debug map 找不到 .o，
# dwarfdump 全都看不出问题，只有断点不命中才暴露。
# 无 lldb / lldb 控制不了进程（沙箱、无开发者模式）时脚本自己报 SKIP，不假红。
debuginfo: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) bash tests/调试信息/断言.sh $(QI)

# 差分模糊：随机生成良类型程序，比 参考求值器 / 无优化 / 最大优化 三份答案。
# 单列一条并且 cargo test 里 #[ignore]，是因为每个程序要编译链接**两次**，
# 12 个程序 ~20 秒，比整套单测（1.8 秒）还慢一个量级 —— 混进 `make test`
# 会让所有人以后都觉得单测慢。
#
# 数量默认 12、种子固定：CI 每次跑同一批程序，红了原样复现。想扩覆盖面就
# 改种子，而不是让它每次随机 —— 随机的红一次就再也复现不出来。
#   QI_FUZZ_COUNT=300 QI_FUZZ_SEED=777000 make fuzz
FUZZ_COUNT ?= 12
FUZZ_SEED ?= 20260822
naming:
	@bash tests/命名规范.sh

fuzz: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) QI_FUZZ_COUNT=$(FUZZ_COUNT) QI_FUZZ_SEED=$(FUZZ_SEED) \
	  cargo test --release --test diff_fuzz -- --ignored --nocapture

# WebAssembly 目标回归：同一个 .qi 原生跑一遍、wasm（wasmtime）跑一遍，stdout 逐字节比。
# 期望就是原生的输出，不维护期望文件。缺 wasmtime / wasm32-wasip1 目标 / wasm 运行时归档
# 时脚本自己 SKIP —— 这三样不是每台机器都有，别把主干门禁拖红。CI 的 Linux job 装齐了它们。
# wasm 运行时归档：cd ../qi-runtime/wasm && cargo build --release --target wasm32-wasip1
wasm: build $(RUNTIME_LIB)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) QI_WASM_RUNTIME_LIB=$(WASM_RUNTIME_LIB) bash tests/wasm/断言.sh $(QI)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) QI_WASM_RUNTIME_LIB=$(WASM_RUNTIME_LIB) bash tests/wasm/http断言.sh $(QI)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) QI_WASM_RUNTIME_LIB=$(WASM_RUNTIME_LIB) bash tests/wasm/llm断言.sh $(QI)
	QI_RUNTIME_LIB=$(RUNTIME_LIB) QI_WASM_RUNTIME_LIB=$(WASM_RUNTIME_LIB) bash tests/wasm/运行断言.sh $(QI)

GRPC_DIR ?= $(firstword $(wildcard $(CURDIR)/../packages/qi-grpc $(CURDIR)/../qi-grpc) $(CURDIR)/../qi-grpc)
grpc: build $(RUNTIME_LIB)
	@if [ -x "$(GRPC_DIR)/跑验收.sh" ]; then \
	  QI_BIN=$(QI) QI_RUNTIME_LIB=$(RUNTIME_LIB) bash "$(GRPC_DIR)/跑验收.sh"; \
	else \
	  echo "没有 $(GRPC_DIR)/跑验收.sh，跳过 gRPC 验收"; \
	fi

# GUI 冒烟。**不进 make ci** —— 它要真开窗，依赖显示环境；make ci 跑在无头机器上
# 只会得到一条永远 SKIP 的噪音用例。CI 里它是单独的 GUI 冒烟 job：Linux 套
# xvfb-run，并设 QI_GUI_REQUIRE=1 让「起不来窗口」直接算失败。
#   本地：make gui-smoke
#   CI：  xvfb-run -a make gui-smoke QI_GUI_REQUIRE=1
QI_GUI_REQUIRE ?= 0
gui-smoke: build $(RUNTIME_GUI_LIB) gui-archive
	QI_RUNTIME_GUI_LIB=$(RUNTIME_GUI_LIB) QI_GUI_REQUIRE=$(QI_GUI_REQUIRE) \
	  bash tests/gui自动化/断言.sh $(QI)

# 归档选择：发布包布局下命令行程序链普通版、GUI 程序链 GUI 版（Linux 上前者不依赖
# libasound）。不开窗，任何机器都能跑；gui-smoke 先跑它。
gui-archive: build $(RUNTIME_LIB) $(RUNTIME_GUI_LIB)
	bash tests/gui自动化/归档选择.sh $(QI) $(RUNTIME_LIB) $(RUNTIME_GUI_LIB)

# 门禁用的 lint。clippy 只挡真 error ——
# 仓库里还有一批历史 warning，现在就上 -D warnings 会让 CI 当场全红；
# 想清理时跑 make lint-strict 看完整清单。
#
# **格式检查故意不在这儿**，见下面 fmt-check。
check:
	cargo clippy --release

# 格式检查。**必须用钉死的 rustfmt 版本跑**（CI 里是
# .github/workflows/ci.yml 的 Format Check job，钉在 1.92.0）。
#
# 为什么单独拎出来：rustfmt 换版本会改主意，尤其是**中文标识符在 import
# 里的排序** —— 新版 stable 要 `{元素类型, Qi类型}`，1.92.0 要
# `{Qi类型, 元素类型}`。谁也不算错，但两边一起跑就必有一边红。
#
# 这个坑踩过一次：Format Check job 早就钉到 1.92.0 了，可 make check 里
# 还留着一份 fmt --check，而 CI 的 Build + Test 用的是浮动 @stable ——
# 于是那个钉子被绕开，stable 一升级，2026.07.29-2 那次发版的 CI 当场变红
# (Format Check 绿、Build + Test 红，看着莫名其妙)。
# 格式检查必须用**跟 CI 一样的 rustfmt 版本**。
#
# CI 的 fmt job 钉在 dtolnay/rust-toolchain@1.92.0（ci.yml 的注释写着「钉死版本，
# 且要与开发机一致」）。可开发机的 stable 会自己往前跑 —— 2026-09-03 本机已经是
# 1.97.1，它的 rustfmt 跟 1.92.0 的排版不一样。后果是**本地 cargo fmt 一跑就把
# CI 弄红**，而且本地 `cargo fmt --all -- --check` 还是绿的，完全看不出来。
# 那次是发版之后才发现：Release 绿、CI 红，8 个我根本没碰过的文件被重排了。
FMT_TOOLCHAIN ?= 1.92.0

fmt-check:
	@rustup toolchain list | grep -q '^$(FMT_TOOLCHAIN)' || { \
	    echo "缺 rustfmt $(FMT_TOOLCHAIN)（CI 钉的就是它）："; \
	    echo "  rustup toolchain install $(FMT_TOOLCHAIN) --component rustfmt --profile minimal"; \
	    exit 1; \
	}
	cargo +$(FMT_TOOLCHAIN) fmt --all -- --check

# 按 CI 那版 rustfmt 格式化。别直接跑 `cargo fmt`，见上面。
fmt:
	cargo +$(FMT_TOOLCHAIN) fmt --all

lint-strict:
	cargo clippy --release -- -D warnings

# CI 的 Build + Test job 跑的就是这条(浮动 @stable 工具链)。
#
# **不含 fmt-check，别加** —— 格式归 CI 里钉死 1.92.0 的那个独立 job。
# 2026-09-03 试着加进来过，当场把 ubuntu/macOS 两个 Build+Test 干红：
# 那两个 job 用浮动 @stable，装不到 1.92.0，fmt-check 的守卫直接 exit 1。
# 发布路径由 `make release` 单独带一道 fmt-check（那是本机跑，有 1.92.0）。
# 本地提交前想全查一遍：make fmt-check ci
ci: check-llvm check naming test test-runtime integration typecheck rc run pkg stdlib regress build-cache ffi-link bindgen examples debuginfo fuzz grpc wasm

install: build $(RUNTIME_LIB)
	QI_PREFIX=$(PREFIX) bash scripts/同步本地构建.sh --跳过构建

version:
	@grep -m1 '^version' Cargo.toml

# 发布：先过完整门禁，再改版本号 → 提交 → 打 tag。tag 不自动推，
# 确认无误后跑 make push-release V=…
#
# 版本号两种写法：tag 用零填充日期 2026.07.29-2，Cargo.toml 去前导零 2026.7.29-2。
# 运行时归档的 tag 钉在 .github/workflows/release.yml 里。钉住是对的
# （发布要可复现），但**忘了跟着 bump 是静默的**：包照样出，用户装上之后
# 一编译就是 `undefined reference to qi_xxx` —— 2026.08.11-1 就是这么出的，
# 运行时还停在 07-29，后来加的 WebSocket/mailbox/JSON 那批符号一个都不在。
# 所以发布前对一次：钉的 tag 必须是 qi-runtime 的最新 tag。
# qi-runtime 与 qi-gui 已合并进本仓同一提交，不再存在跨仓 tag 漂移。
check-runtime-pin:
	@test -f "$(RUNTIME_DIR)/Cargo.toml" && test -f "qi-gui/Cargo.toml"
	@echo "仓内 qi-runtime 与 qi-gui 就绪（同仓同提交，无需跨仓钉 tag）"

release:
ifndef V
	$(error 用法: make release V=2026.07.29-2)
endif
	@echo "==> 运行时 tag"
	$(MAKE) check-runtime-pin
	@echo "==> 格式（用 CI 钉的 rustfmt —— 本机 stable 版本不同，直接 cargo fmt 查不出来）"
	$(MAKE) fmt-check
	@echo "==> 门禁"
	$(MAKE) ci
	@echo "==> 改版本号 $(V)"
	@cargo_v=$$(echo "$(V)" | sed 's/\.0*\([0-9]\)/.\1/g'); \
	  sed -i.bak "s/^version = \".*\"/version = \"$$cargo_v\"/" Cargo.toml && rm -f Cargo.toml.bak; \
	  echo "    Cargo.toml → $$cargo_v"
	@echo "==> 重建（版本号进二进制）"
	cargo build --release
	@$(QI) --version
	@echo "==> 提交 + 打 tag"
	git add Cargo.toml
	git commit -m "release: $(V)"
	git tag -a $(V) -m "$(V)"
	@echo ""
	@echo "已打 tag $(V)。确认后推："
	@echo "  make push-release V=$(V)"

push-release:
ifndef V
	$(error 用法: make push-release V=2026.07.29-2)
endif
	git push origin main
	git push origin $(V)
	@echo "已推 $(V)，Release workflow 开始构建三平台产物。"

clean:
	cargo clean
