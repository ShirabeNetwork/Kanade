#!/usr/bin/env bash
# Put the package for Android into the Maven registry of GitHub Packages.
#
#   scripts/github-packages.sh <kanade-maven-….zip>
#
# The files go there as they are in the release. Needs Maven, and a GITHUB_TOKEN
# that may write packages of GITHUB_REPOSITORY. A version can go there only once.
set -euo pipefail

from=$(mktemp -d)
trap 'rm -r "$from"' EXIT
unzip -q "$1" -d "$from"
pom=$(echo "$from"/io/github/shirabenetwork/kanade-android/*/*.pom)
files=${pom%.pom}
cat >"$from/settings.xml" <<'X'
<settings>
  <servers>
    <server>
      <id>github</id>
      <username>x-access-token</username>
      <password>${env.GITHUB_TOKEN}</password>
    </server>
  </servers>
</settings>
X
# The module is what Gradle reads instead of the pom. It has no classifier.
mvn -B -ntp -s "$from/settings.xml" org.apache.maven.plugins:maven-deploy-plugin:3.1.4:deploy-file \
    -DrepositoryId=github -Durl="https://maven.pkg.github.com/$GITHUB_REPOSITORY" \
    -DpomFile="$pom" -Dfile="$files.aar" \
    -Dfiles="$files.module,$files-sources.jar" -Dtypes=module,jar -Dclassifiers=,sources
