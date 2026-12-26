# release job 诊断 run=51960697442 attempt=1
```
$ uname/rs
Linux runnervmee2he 7.0.0-1024-azure #25-Ubuntu SMP PREEMPT Wed Dec  2 14:21:04 UTC 2026 x86_64 GNU/Linux

$ gh --version
gh version 2.107.0 (2026-12-10)
https://github.com/cli/cli/releases/tag/v2.107.0
$ find $GITHUB_WORKSPACE/out（artifact 解下来的结构）
/home/runner/work/exchange/exchange/out
/home/runner/work/exchange/exchange/out/stubd-macos-alt
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.27
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.27/SHA256SUMS.txt
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.27/VERSION
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.27/stubd-0.1.27-macos-arm64.tar.gz
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.27/MANIFEST.json
/home/runner/work/exchange/exchange/out/stubd-macos-alt/0.1.27/stubd-0.1.27-macos-x86_64.tar.gz
/home/runner/work/exchange/exchange/out/stubd-linux
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.27
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.27/SHA256SUMS.txt
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.27/stubd-0.1.27-windows-x86_64.zip
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.27/VERSION
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.27/stubd-0.1.27-linux-arm64.tar.gz
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.27/stubd-0.1.27-linux-x86_64.tar.gz
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.27/MANIFEST.json
$ 待上传清单 /tmp/files.txt
out/stubd-linux/0.1.27/stubd-0.1.27-linux-arm64.tar.gz
out/stubd-linux/0.1.27/stubd-0.1.27-linux-x86_64.tar.gz
out/stubd-linux/0.1.27/stubd-0.1.27-windows-x86_64.zip
out/stubd-macos-alt/0.1.27/stubd-0.1.27-macos-arm64.tar.gz
out/stubd-macos-alt/0.1.27/stubd-0.1.27-macos-x86_64.tar.gz
$ gh stderr
```
