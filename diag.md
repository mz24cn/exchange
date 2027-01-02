# release job 诊断 run=53265141932 attempt=1
```
$ uname/rs
Linux runnervmtxfie 7.0.0-1024-azure #25-Ubuntu SMP PREEMPT Wed Dec  2 14:21:04 UTC 2026 x86_64 GNU/Linux

$ gh --version
gh version 2.108.0 (2026-12-16)
https://github.com/cli/cli/releases/tag/v2.108.0
$ find $GITHUB_WORKSPACE/out（artifact 解下来的结构）
/home/runner/work/exchange/exchange/out
/home/runner/work/exchange/exchange/out/stubd-linux
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.36
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.36/stubd-0.1.36-windows-x86_64-install.ps1
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.36/MANIFEST.json
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.36/stubd-0.1.36-linux-x86_64-install.sh
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.36/VERSION
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.36/SHA256SUMS.txt
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.36/stubd-0.1.36-linux-arm64-install.sh
/home/runner/work/exchange/exchange/out/stubd-macos-alt
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.36
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.36/stubd-0.1.36-macos-arm64-install.sh
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.36/MANIFEST.json
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.36/stubd-0.1.36-macos-x86_64-install.sh
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.36/VERSION
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.36/SHA256SUMS.txt
/home/runner/work/exchange/exchange/out/stubd-macos
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.36
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.36/stubd-0.1.36-macos-arm64-install.sh
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.36/MANIFEST.json
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.36/stubd-0.1.36-macos-x86_64-install.sh
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.36/VERSION
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.36/SHA256SUMS.txt
$ 待上传清单 /tmp/files.txt
out/stubd-linux/0.1.36/stubd-0.1.36-linux-arm64-install.sh
out/stubd-linux/0.1.36/stubd-0.1.36-linux-x86_64-install.sh
out/stubd-linux/0.1.36/stubd-0.1.36-windows-x86_64-install.ps1
out/stubd-macos-alt/0.1.36/stubd-0.1.36-macos-arm64-install.sh
out/stubd-macos-alt/0.1.36/stubd-0.1.36-macos-x86_64-install.sh
$ gh stderr
```
