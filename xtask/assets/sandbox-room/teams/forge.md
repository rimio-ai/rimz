---
leader: coder
stages: [Build, Review, Ship]
roles:
  - role: coder
    profile: worker
    owns: [Build, Ship]
  - role: reviewer
    profile: worker
    owns: [Review]
---
Complete the work.
