# mdnote-core：移植规则

把仓库根目录的 Go 后端移植为 Rust 库。Go 代码（含工作区里尚未提交的版本）和旧测试是行为规格，
细节以它们为准，不要自行设计新行为。总体方案见
`docs/superpowers/plans/2026-12-23-native-rewrite-master.md`。

- 只改分配给你的文件。不改 `Cargo.toml`、`lib.rs`、其他模块和仓库其他部分；缺依赖或接口时在回复里说明。
- 不执行 git 写操作，不推送，不联网（测试里只允许 127.0.0.1）。
- 绝不读写 `D:\MDNote`（真实笔记）和 `build\bin`。测试只用临时目录。
- 库函数不得自己查找 exe 所在目录：所有路径由参数传入。
- 不引入 tokio 或其他依赖，用标准库和 `Cargo.toml` 里已有的依赖。
- 会丢数据的地方宁可报错也不猜：不确定就不删除、不覆盖。库代码不 `unwrap` 外部输入。
- 错误用 `Result<_, String>` 或 `io::Error`，给用户看的文字保留 Go 版的中英文两种（`i18n::Lang`）。
- 文件格式必须与 2.5 双向兼容。
- 注释用英文、简短，只写代码看不出来的原因。代码紧凑，不要多余抽象。
- 测试写在各模块末尾 `#[cfg(test)] mod tests`。旧的 Go 测试逐个移植，名字对应。

构建（Windows，PowerShell）：

```powershell
$env:PATH = "D:\Program\llvm-mingw\bin;$env:PATH"
$env:RUSTFLAGS = '-C linker=ld.lld.exe -C linker-flavor=ld -C link-self-contained=yes'
$env:CARGO_BUILD_JOBS = '6'
cargo +stable-x86_64-pc-windows-gnu test --offline
```
