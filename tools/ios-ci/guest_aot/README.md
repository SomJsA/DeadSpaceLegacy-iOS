# AOT 转译记录

`translate.py` 每次生成 C 分片时同步写入 `translation-record.json` 和 `translation-instructions.tsv.gz`。命令行默认把这份记录按清单 SHA-256 另存到输出目录旁的 `translation-history/`。可传 `--translation-history` 指向长期保留的私有目录。相同记录复用已核文件，清理 C 分片或 Cargo 缓存时保留历史目录。

```text
python tools/ios-ci/guest_aot/translate.py --input <aot-input.json> --output <本次生成目录> --translation-history <私有历史目录>
```

清单保留原始镜像和输入描述文件的 SHA-256、加载基址、可执行段的文件偏移和虚拟地址、有效生成选项、工具源码哈希，以及每个生成 C 分片的哈希。压缩 TSV 每行是一条实际发出的来宾分派入口，含镜像、绝对来宾 PC、镜像内偏移、ARM／Thumb、指令宽度、助记符、降低状态和所在分片。`lowered` 表示生成了语义；`unsupported_case` 表示存在分派入口但该指令没有降低语义。现有 `coverage.json` 另列解析失败、未处理目标和缺失类型，保持原格式和哈希口径。

换目标架构或后端时，用原始镜像 SHA-256、镜像内偏移和指令模式关联同一条来宾指令，再根据可执行段定位需要重新译码的字节。这份记录只存索引信息，原版可执行代码和游戏资产仍从已核原件取得。原始 C 分片属于具体生成批次，应由新后端生成对应产物。

生成、对象编译、宿主链接与真机执行各有证据。对象清单和链接回执会引用已核的转译记录，校验依据仍是实际分片与对象。真机报告另保留宿主与符号 UUID、同次进程、严格模式、用例和漏译地址。场景通过证明该路线执行成功。采样地址、严格停点和解释器参考各自保留，不计作逐地址的严格 AOT 执行证明。
