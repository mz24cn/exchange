# release job 诊断 run=48978003315 attempt=1
```
$ uname/rs
Linux runnervm5g69j 7.0.0-1020-azure #21-Ubuntu SMP PREEMPT Tue Oct 27 22:34:38 UTC 2026 x86_64 GNU/Linux

$ gh --version
gh version 2.106.0 (2026-11-25)
https://github.com/cli/cli/releases/tag/v2.106.0
$ find $GITHUB_WORKSPACE/out（artifact 解下来的结构）
/home/runner/work/exchange/exchange/out
/home/runner/work/exchange/exchange/out/stubd-macos
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.8
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.8/stubd-0.1.8-macos-arm64.tar.gz
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.8/SHA256SUMS.txt
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.8/stubd-0.1.8-macos-x86_64.tar.gz
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.8/MANIFEST.json
/home/runner/work/exchange/exchange/out/stubd-macos/0.1.8/VERSION
/home/runner/work/exchange/exchange/out/stubd-linux
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.8
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.8/SHA256SUMS.txt
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.8/stubd-0.1.8-windows-x86_64.zip
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.8/stubd-0.1.8-linux-x86_64.tar.gz
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.8/MANIFEST.json
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.8/VERSION
/home/runner/work/exchange/exchange/out/stubd-linux/0.1.8/stubd-0.1.8-linux-arm64.tar.gz
$ 待上传清单 /tmp/files.txt
out/stubd-linux/0.1.8/stubd-0.1.8-linux-arm64.tar.gz
out/stubd-linux/0.1.8/stubd-0.1.8-linux-x86_64.tar.gz
out/stubd-linux/0.1.8/stubd-0.1.8-windows-x86_64.zip
out/stubd-macos/0.1.8/stubd-0.1.8-macos-arm64.tar.gz
out/stubd-macos/0.1.8/stubd-0.1.8-macos-x86_64.tar.gz
$ gh stderr
```
