<?php

class Row { public function run() {} }
class Fox { public function run() {} }

function make(): Row { return load(); }

function chained() { make()->run(); }
