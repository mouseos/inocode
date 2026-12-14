# 自分の料金と順位をメインのエージェントに知らせる設計の研究根拠

## 対象と範囲

- 対象の設計: メインのエージェント（自分で作業するか、別のモデルのメンバーに任せるかを選べる）に、メンバーの料金と用途別ベンチマーク順位（コーディング、エージェント作業、推論）だけでなく、**自分自身のモデルの料金**（トークン単価、無料、リクエスト単位のクレジット、定額）と**自分自身の順位**も文脈に書いて渡し、費用と能力を比べて「自分でやるか任せるか」を判断させる。
- 調べた問い:
  1. LLM のエージェントに費用・予算の情報（自分の、またはツールやサブエージェントの）を明示すると、費用対効果や判断の質が上がるという研究はあるか。
  2. (a) LLM 自身が文脈中の費用情報を読んで判断する研究と、(b) 外部の学習済みルーター（この設計を直接は裏付けない）を区別する。
  3. モデルが自分の能力を見誤る（過信する）という証拠はあるか（この設計の限界）。
- 調査日: 2026-12-14。論文の内容は arXiv の要旨ページと本文（HTML 版）から確認した。本文を読めていない箇所は「不明」と書く。

## 結論

- **状態の判定: 直接の学術根拠は未確認（`RESEARCH_SUPPORTED` とは言えない）。間接的な根拠はある。**
- 「**メンバー（任せる先）の料金と能力の説明を文脈に書き、LLM 自身が任せるかどうかを判断する**」構成は、査読前の実証研究 1 件（Saad ら 2026）で、能力の大きな低下なしに費用を下げたと報告されている。ただし料金情報そのものの効果は切り分けられていない。
- 「**残り予算を文脈に書き続けると、同じ精度をより少ない費用で出せる**」ことは査読付き研究（BATS、COLM 2026／TALE、Findings of ACL 2025）で示されている。ただしこれは「残り回数・トークン数」の情報で、モデルの単価や順位ではない。
- 「**メインのエージェント自身の料金と順位を書く**」部分を、書かない場合と比べて評価した研究は見つからなかった。
- 能力の説明が定性的・不正確だと LLM の選択が悪くなるという結果（Smirnova ら 2026、査読付き）と、能力の情報を明示すると割り当てが良くなるという結果（Amayuelas ら 2025、査読前）は、順位という定量的な情報を渡すことの間接的な裏付けになる。
- 一方で、LLM は自分の成功確率を一貫して高く見積もる（過信する）ことが複数の研究で示されており、「自分でやる」側に判断が偏る恐れがある。

## (a) LLM 自身が文脈中の費用・能力の情報を読んで判断する研究

### Saad, Rahman, Sharma (2026) 学習なしの委任がソフトウェア開発のマルチエージェントの費用効率を上げるかの実証研究

- 書誌: Mootez Saad, Mohammad Masudur Rahman, Tushar Sharma. "Does Training-Free Delegation Improve Cost Efficiency in Multi-Agent Software Engineering Systems? An Empirical Study." arXiv:2612.02273, 2026-12-01.
- 査読: **査読前（プレプリント）**。ジャーナルへ投稿中と記載。
- URL: https://arxiv.org/abs/2612.02273
- 主張: 最前線のモデルをオーケストレーターとし、より安い読み取り専用の委任先に小作業を任せられるようにすると、性能の有意な低下なしに費用が下がる。
- 設定:
  - オーケストレーター: Haiku 4.5、Kimi 2.6。
  - 委任先: Gemma 4 26B A4B、Qwen3 30B A3B Instruct、Nemotron 3 Nano 30B A3B。
  - オーケストレーターのプロンプトに、各委任先の**能力の説明とトークン単価の表**を入れる（行の順番は実行ごとに入れ替え）。ベンチマーク順位は入れていない。学習済みのルーティング方針はなく、文脈内で判断する。
  - 課題: SWE-Bench Pro（課題解決）、c-CRAB（コードレビュー）。各 100 件、1 回ずつ実行、温度 0。上限 250 ステップ・2 ドル。
  - 比較: 委任できる場合とできない場合（同じモデル・同じ環境）。
- 結果:
  - 費用の中央値の削減: SWE-Bench Pro で Haiku 13.6%、Kimi 13.0%。c-CRAB で Haiku 44.8%、Kimi 82.6%。
  - 解決率: SWE-Bench Pro で Haiku 30%→31%、Kimi 43%→41%。c-CRAB で Haiku 18%→15%、Kimi 18%→19%。いずれも統計的に有意な差はない。
  - 400 組の実行の合計費用: 434.8 ドル→313.2 ドル。そのうち委任先の費用は 3.58 ドル。
  - 費用が下がった主な理由は、委任先が安いことではなく、オーケストレーター自身の作業の手順が短くなった（同じコマンドの繰り返しや終盤の空回りが減った）こと。
  - 委任先の選び方は偏っていた（Kimi 2.6 は SWE-Bench Pro の委任の 94% を Qwen3 30B に送った）。著者は、Qwen3 の出力単価が最も安く、説明がコーディング向けだったことが一因と推測しているが、それが最適だったかは確認できていない。Haiku の SWE-Bench Pro ではプロンプト内の位置で選び方が変わった。
- 限界（著者の記載）: オーケストレーター 2 種・課題 2 種・各 100 件・1 回実行。委任先は読み取り専用で 3 モデル固定。費用は API 料金のみ。有意差がないことは「大きな低下がない」ことを示すだけで、同等性の証明ではない。
- 適用度: **直接に近いが不完全**。「任せる先の料金と能力を文脈に書いて LLM に判断させる」構成そのものの実測。ただし (1) 料金情報を書かない場合との比較がなく、料金情報の効果は分からない、(2) オーケストレーター自身の料金を書いたかは不明、(3) 順位（ベンチマーク）情報は書いていない、(4) 査読前。

### Liu ら (2025/2026) 予算を意識したツール利用（Budget Tracker と BATS）

- 書誌: Tengxiao Liu, Zifeng Wang, Jin Miao, I-Hung Hsu, Jun Yan, Jiefeng Chen, Rujun Han, Fangyuan Xu, Yanfei Chen, Ke Jiang, Samira Daruki, Yi Liang, William Yang Wang, Tomas Pfister, Chen-Yu Lee. "Budget-Aware Tool Use Enables Effective Agent Scaling." arXiv:2511.17006（v1 2025-11-21、v2 2026-08-17）。
- 査読: **COLM 2026 採択**（arXiv のコメント欄による）。
- URL: https://arxiv.org/abs/2511.17006
- 主張: ツール呼び出しの予算を増やしてもエージェントの性能は頭打ちになる。原因は予算を意識していないこと。残り予算を文脈に書き続けると、少ない費用で同じ精度が出せ、予算を増やしたときの伸びも続く。
- 設定:
  - Budget Tracker: 最初のターンに予算の使い方の方針を書き、各ツール応答の後に `<budget>` ブロックで各ツールの使用回数と残り回数を文脈に追加する。プロンプトだけで実現する（学習なし）。
  - BATS: 予算の情報をもとに、計画と検証の戦略を切り替える（深掘りするか、別の道へ移るか）。
  - モデル: Gemini-2.5-Pro、Gemini-2.5-Flash、Claude-Sonnet-4（検索課題）。τ²-bench は Gemini-2.5-Flash、SWE-bench Verified は Gemini-3-Flash-Preview。
  - 課題: BrowseComp（1,266 問）、BrowseComp-ZH（289 問）、HLE-Search（200 問）、τ²-bench、SWE-bench Verified。
  - 費用はトークンとツール利用をまとめた統一の指標で測る。
- 結果:
  - 予算 100 での正答率（ReAct → Budget Tracker）: Gemini-2.5-Pro は BrowseComp 12.6→14.6、BrowseComp-ZH 31.5→32.9、HLE-Search 20.5→21.8。Claude-Sonnet-4 は BrowseComp 12.2→14.0、BrowseComp-ZH 29.1→31.1、HLE-Search 20.5→23.0。
  - Gemini-2.5-Pro・BrowseComp: ReAct（予算 100）は正答率 12.6%・費用 9.9 セント。Budget Tracker（予算 10）は 12.8%・6.8 セント。検索の呼び出しが約 40%、閲覧が約 20%、費用が約 31% 少ない。
  - SWE-bench Verified（予算 50）: 解決率 36.8%→55.4%。τ²-bench（予算 10）: Avg@4 47.8%→55.5%。
  - BATS（予算 100、Gemini-2.5-Pro）: BrowseComp 24.6、BrowseComp-ZH 46.0、HLE-Search 27.0（ReAct は 12.6、31.5、20.5）。
- 限界: 予算はツール呼び出しの回数で、トークン単価やモデルの料金ではない。BrowseComp-ZH と HLE-Search は件数が少なくばらつきがある。HLE-Search の基準値は他の論文から引用。付録の限界の節は今回読めていない（不明）。
- 適用度: **間接**。「LLM 自身が文脈中の費用情報を読んで行動を変え、費用対効果が上がる」ことの査読付きの裏付け。ただし情報は残り回数で、モデル間の単価比較や「自分でやるか任せるか」の判断ではない。

### Han ら (2025) トークン予算を意識した LLM の推論（TALE）

- 書誌: Tingxu Han, Zhenting Wang, Chunrong Fang, Shiyu Zhao, Shiqing Ma, Zhenyu Chen. "Token-Budget-Aware LLM Reasoning." Findings of the Association for Computational Linguistics: ACL 2025, pp. 24842–24855.
- 査読: **査読付き**（Findings of ACL 2025）。
- DOI: 10.18653/v1/2025.findings-acl.1274 / https://aclanthology.org/2025.findings-acl.1274/ / arXiv:2412.18547
- 主張: 問題ごとに見積もったトークン予算をプロンプトに書くと、推論のトークン数を大きく減らしつつ精度の低下を小さく抑えられる。
- 結果: arXiv v5 の要旨では、プロンプトに予算を書く方法（TALE-EP）でトークン使用量が平均 67% 減り、精度の低下は 3% 未満。v1 では 68.64% 減・5% 未満の低下。版によって数値が違うため、正確な値は出版版で確認が必要。
- 限界: 予算が小さすぎると LLM は予算に従わない（著者は「トークン弾性」と呼ぶ）。数学などの推論課題が対象で、エージェント作業ではない。
- 適用度: **間接**。費用の情報を文脈に書くと LLM の行動が費用を意識したものに変わることの裏付け。モデル選択や委任の判断ではない。

### Amayuelas ら (2025) マルチエージェント LLM の自己資源配分

- 書誌: Alfonso Amayuelas, Jingbo Yang, Saaket Agashe, Ashwin Nagarajan, Antonis Antoniades, Xin Eric Wang, William Wang. "Self-Resource Allocation in Multi-Agent LLM Systems." arXiv:2504.02051, 2025。
- 査読: **査読前（プレプリント）**。
- URL: https://arxiv.org/abs/2504.02051
- 主張: LLM は費用・効率・性能を考えて複数のエージェントに作業を割り当てられる。働き手の能力について明示的な情報を与えると、特に性能の低い働き手が混じるときに割り当てが良くなる。
- 結果の数値: 要旨には費用に関する具体的な数値はない。本文は未確認（不明）。
- 適用度: **間接**。「能力の情報（順位に相当）を明示すると割り当ての判断が良くなる」ことの裏付け。費用の情報の効果は要旨からは不明。

### Zhang, Feng, You (2025) Router-R1（LLM 自身が考えながらモデルを呼び分ける。ただし強化学習で訓練）

- 書誌: Haozhen Zhang, Tao Feng, Jiaxuan You. "Router-R1: Teaching LLMs Multi-Round Routing and Aggregation via Reinforcement Learning." NeurIPS 2025。
- 査読: **査読付き**（NeurIPS 2025）。
- URL: https://arxiv.org/abs/2506.09033 / https://neurips.cc/virtual/2025/poster/119214
- 主張: ルーター自体を LLM とし、「考える」行動と「別のモデルを呼ぶ」行動を交互に行わせる。報酬に費用の項（API 単価 × 出力トークン数に反比例）を入れて PPO で訓練する。料金・遅延・性能例といった簡単な説明を条件にして選ぶため、再訓練なしで新しい候補モデルに対応できる。
- 結果: 7 種の一般・多段の質問応答ベンチマークで、強い基準手法より高い性能と費用管理を示したと報告。具体的な数値は今回確認していない（不明）。
- 適用度: **間接**。LLM が料金の説明を読んで呼び分ける点は設計に近いが、強化学習で訓練した専用モデルであり、汎用モデルにプロンプトで料金を渡すだけの設計の裏付けにはならない。質問応答が対象で、コーディングのエージェントではない。

### Aggarwal, Madaan ら (2024) AutoMix

- 書誌: Pranjal Aggarwal, Aman Madaan ほか. "AutoMix: Automatically Mixing Language Models." NeurIPS 2024。arXiv:2310.12963。
- 査読: **査読付き**（NeurIPS 2024）。
- 主張: 小さなモデルが答え、同じモデルが自分の答えを検証し、検証が疑わしいときだけ大きなモデルに回す。自己検証は誤りが多いため、POMDP による判定器を重ねる。
- 結果: 5 つのモデル・5 つのデータセットで、同等の性能で計算費用を 50% 超削減と報告。
- 適用度: **間接**。「自分で処理するか強いモデルに回すか」を LLM の自己評価で決める点は近いが、料金の情報はプロンプトに入れておらず、最終判断は外部の判定器が行う。

## (b) 外部の学習済みルーター（この設計を直接は裏付けない）

以下は、LLM とは別の仕組みがどのモデルを使うかを決める研究。費用を意識したモデルの使い分けで費用を大きく下げられることは示しているが、「LLM が文脈中の料金を読んで判断する」ことの裏付けにはならない。

- **FrugalGPT**: Lingjiao Chen, Matei Zaharia, James Zou. "FrugalGPT: How to Use Large Language Models While Reducing Cost and Improving Performance." Transactions on Machine Learning Research, 2024（12 月）。arXiv:2305.05176。査読付き。質問ごとに安いモデルから順に試し、学習済みの採点器が合格としたら止める（カスケード）。適用度: 該当しない（外部の採点器が判断）。
- **RouteLLM**: Isaac Ong, Amjad Almahairi, Vincent Wu, Wei-Lin Chiang, Tianhao Wu, Joseph E. Gonzalez, M. Waleed Kadous, Ion Stoica. "RouteLLM: Learning to Route LLMs with Preference Data." ICLR 2025。arXiv:2406.18665。査読付き。人の好みのデータで強いモデルと弱いモデルの振り分けを学習する。適用度: 該当しない。
- **DiSRouter**: Hang Zheng ほか. "DiSRouter: Distributed Self-Routing for LLM Selections." arXiv:2510.19208（2025、2026 改訂）。査読前。各 LLM が自分の能力を判断して答えるか次へ回すかを決めるが、その自己認識は 2 段階の訓練で強化している。適用度: 間接（訓練が前提）。
- **Smirnova ら (2026) 費用を意識したモデルの組み合わせ（CAMO）**: Daria Smirnova, Hamid Nasiri, Marta Adamska, Zhengxin Yu, Peter Garraghan. "Cost-Aware Model Orchestration for LLM-based Systems." EuroMLSys '26。arXiv:2512.01099。査読付き（ワークショップ）。
  - LLM のオーケストレーター（JARVIS/HuggingGPT、画像の 4 課題）が、モデルの定性的な説明（いいね数など）から選ぶと、選択が偏り最適でない。例: 画像説明の課題で「いいね」の多い ViT-GPT2 を 100% 選んだ（正答率 0.284、12.7 J）が、より正確な BLIP-Capt-B（0.315、12.5 J）は一度も選ばなかった。人気の情報を消しても、説明にない根拠を挙げて特定のモデルを 99.82% 選んだ。
  - 提案手法は、測定した精度とエネルギー費用から外部の仕組みが選ぶ（LLM には選ばせない）。精度 0.90%〜11.92% 向上、エネルギー効率最大 54% 向上。
  - 適用度: 判断方法としては該当しない（外部で選ぶ）。ただし「LLM に定性的な説明だけを渡すと選択を誤る」という結果は、順位や単価のような定量的な情報を渡すべき理由の間接的な裏付けであり、同時に「LLM に選ばせること自体の危うさ」を示す。
- **Lai, Chen, Ye (2026) ルーターの払いすぎ**: "When LLM Routers Overpay: The Cost of Strong-Model Preference." arXiv:2602.03478。NeurIPS 2026 採択（arXiv のコメント欄による）。予算に余裕があると、既存のルーターは安いモデルで同じ結果が出る場合でも最も強く高いモデルを選びがちになる。具体的な数値は要旨にない（不明）。適用度: 外部ルーターの研究だが、「強いモデルを選びすぎる」偏りは、メインのエージェントが自分（強いモデル）でやり続ける偏りと似た問題として参考になる。

## (3) 自分の能力を見誤る（過信する）という証拠 — この設計の限界

- **Kaddour ら (2026)**: Jean Kaddour, Srijan Patel, Gbètondji Dovonon, Leo Richter, Pasquale Minervini, Matt J. Kusner. "Agentic Uncertainty Reveals Agentic Overconfidence." arXiv:2602.06948。arXiv のページに採択先の記載はない（ICLR 2026 のサイトに掲載があるが、本会議かワークショップかは確認できていない。不明）。
  - 実行前・実行中・実行後に、エージェントに成功確率を見積もらせた。成功率 22% のエージェントが 77% の成功を予測した例がある。SWE-Bench Pro では、GPT-5.2-Codex を使った実行後の自己評価が平均 73% の成功を予測し、実際は 35%（100 件）。
  - 情報の少ない実行前の評価の方が、実行後の見直しより成功と失敗をよく見分けることが多い（常に有意ではない）。評価を「バグ探し」として問い直すと最もよく較正された。
- **Barkan, Black, Sourbut (2025)**: Casey O. Barkan, Sid Black, Oliver Sourbut. "Do Large Language Models Know What They Are Capable Of?" arXiv:2512.24661。査読前（arXiv のページに採択先の記載なし）。
  - 調べたすべての LLM が過信していた。ただし多くは成功と失敗を偶然より良く見分けられる。新しく大きいモデルが見分けに優れるとは限らない（Claude のモデルは例外）。多段のエージェント課題では、進むにつれてさらに過信するモデルがある。推論モデルは非推論モデルと同等かそれ以下。
  - 各モデルの判断は自分の見積もった確率に対しては合理的だが、その確率が楽観的すぎるため、失敗の代償が大きい課題を引き受けるかの判断が悪くなる。失敗の経験を文脈に入れると改善するモデルもある。
- **Xiong ら (2024)**: Miao Xiong ほか. "Can LLMs Express Their Uncertainty? An Empirical Evaluation of Confidence Elicitation in LLMs." ICLR 2024。arXiv:2306.13063。査読付き。言葉で述べる確信度は 80%〜100% に集中し過信の傾向がある。GPT-3、GPT-3.5、Vicuna の平均 ECE は 0.377 超。
- **Kadavath ら (2022)**: Saurav Kadavath ほか. "Language Models (Mostly) Know What They Know." arXiv:2207.05221。査読前。大きなモデルは形式の整った多肢選択問題では比較的よく較正されており、「自分が答えを知っているか」を予測できるが、分布の異なる課題では較正が崩れる。（今回は要旨を再確認していない。内容は既知の要旨による。）
- この設計への意味: メインのエージェントに自分の順位を書いても、モデルは自分の成功確率を高く見積もりがちなので、「自分でやる」方へ偏る恐れがある。一方で Barkan らは、判断そのものは自分の見積もりに対して合理的だと報告しており、外部の客観的な情報（ベンチマーク順位）を渡すことは、楽観的な自己評価を補う手段になりうる。ただしそれを確かめた研究は見つかっていない（推測）。

## 検証済み・未検証の主張

| 主張 | 状態 | 根拠 |
|---|---|---|
| 残り予算を文脈に書き続けると、同じ精度をより少ない費用で出せる | 論文の結果（査読付き） | Liu ら（COLM 2026）、Han ら（Findings of ACL 2025） |
| 任せる先の料金と能力の説明を文脈に書いて LLM に委任を判断させると、性能の有意な低下なしに費用が下がる | 論文の結果（査読前、料金情報の効果は切り分けなし） | Saad ら 2026 |
| 能力の情報を明示すると LLM の割り当てが良くなる | 論文の結果（査読前） | Amayuelas ら 2025 |
| 定性的な説明だけでは LLM のモデル選択は偏り、誤る | 論文の結果（査読付きワークショップ） | Smirnova ら 2026 |
| メインのエージェント**自身**の料金と順位を書くと、自分でやるか任せるかの判断が良くなる | **未検証**（直接の研究は見つからない） | なし |
| LLM は自分の成功確率を高く見積もる | 論文の結果（査読付き 1 件、査読前 2 件以上） | Xiong ら 2024、Kaddour ら 2026、Barkan ら 2025 |

## この設計に必要な判断

- 直接の学術根拠が確認できないため、プロジェクトの規則（AGENTS.md 第 3 節）では、「自分自身の料金と順位を文脈に書く」部分は `UNSUPPORTED_PENDING` として扱い、実装の前にユーザーの明示的な承認が必要。
- メンバーの料金と能力を書く部分は、Saad ら（査読前）が同じ構成を実測しているが、料金情報を書かない場合との比較はない。

## プロジェクトでの検証方法の案

研究の結果だけで成功とはみなさず、プロジェクト内で次を測る。

- 同じ課題・同じメンバー構成で、(1) 料金と順位を書かない、(2) メンバーの分だけ書く、(3) 自分の分も書く、の 3 通りを比べ、解決率・合計費用・委任の回数と委任先の偏りを記録する。
- プロンプト内の並び順を入れ替えて、位置による偏りがないか確かめる（Saad らで位置の影響が見られたため）。
- 自分が強いモデルの場合に「自分でやり続ける」偏り、弱いモデルの場合に「任せすぎる」偏りがないかを確認する。

## 出典 URL 一覧

- https://arxiv.org/abs/2612.02273
- https://arxiv.org/abs/2511.17006
- https://aclanthology.org/2025.findings-acl.1274/
- https://arxiv.org/abs/2504.02051
- https://arxiv.org/abs/2506.09033
- https://arxiv.org/abs/2310.12963
- https://arxiv.org/abs/2305.05176
- https://arxiv.org/abs/2406.18665
- https://arxiv.org/abs/2510.19208
- https://arxiv.org/abs/2512.01099
- https://arxiv.org/abs/2602.03478
- https://arxiv.org/abs/2602.06948
- https://arxiv.org/abs/2512.24661
- https://arxiv.org/abs/2306.13063
- https://arxiv.org/abs/2207.05221
