#!/bin/sh
# Test-only reference dependencies. Run from the repository root.
set -eu
mkdir -p target
cd target
curl -fsSL --retry 3 https://ftp.gnu.org/gnu/parallel/parallel-20261222.tar.bz2 -o parallel-20261222.tar.bz2
curl -fsSL --retry 3 https://cpan.metacpan.org/authors/id/I/IS/ISHIGAKI/Text-CSV-2.06.tar.gz -o Text-CSV-2.06.tar.gz
echo '12fff24f1e78d0d7c8ae68897905162226098723c0e5e58faacbec060ea84d7f  parallel-20261222.tar.bz2' | shasum -a 256 --check
echo 'dfcaec925a788b0ba41e51bc6d16e21b0e98b4c7af9b79395090add75f5e506f  Text-CSV-2.06.tar.gz' | shasum -a 256 --check
tar -xjf parallel-20261222.tar.bz2 parallel-20261222/src/parallel parallel-20261222/src/parcat
tar -xzf Text-CSV-2.06.tar.gz Text-CSV-2.06/lib
export GNU_PARALLEL="$PWD/parallel-20261222/src/parallel"
cd ..
cargo test --locked --tests -- --ignored --nocapture
